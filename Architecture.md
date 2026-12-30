# Architecture.md — Motor de Observabilidad de Frontera y Topología

## 1. Visión General
Sistema de monitoreo distribuido de última generación que toma la eficiencia y el modelo agente-servidor de Zabbix, pero elimina el almacenamiento masivo de series temporales crudas (TSDB). El procesamiento estadístico ocurre en la frontera (*Edge*), el núcleo razona sobre un grafo de dependencias en memoria y toda la operación se expone mediante un motor de consultas y el protocolo **MCP (Model Context Protocol)**.

### Principios de Diseño Obligatorios
* **Cero TSDB:** No se almacenan métricas crudas; solo se transmiten y persisten cambios de estado, anomalías y resúmenes procesados en el agente.
* **Configuración como Código Compilada:** Las reglas se definen en YAML/JSON, se validan estáticamente y se compilan a un artefacto binario inmutable antes de distribuirse.
* **Extensibilidad Aislada (WASM):** El núcleo y el agente se extienden exclusivamente mediante plugins pre-compilados en **WebAssembly (WASM/WASI)** firmados criptográficamente.
* **Transporte Seguro y Multiplexado:** Toda comunicación opera sobre **gRPC (HTTP/2)** con **mTLS obligatorio**.
* **Resiliencia Activa:** El control de **backpressure** y la reconexión con **jitter** son obligatorios para evitar saturación en cascada y tormentas de reconexión.
* **Topología como Ciudadano de Primera Clase:** La supresión de alertas y el análisis de causa raíz (RCA) se resuelven matemáticamente mediante teoría de grafos.

---

## 2. Stack Tecnológico Recomendado

| Capa | Opción A: Rust (Recomendada) | Opción B: Go |
| :--- | :--- | :--- |
| **Núcleo y Agente** | `Tokio` (async) | `goroutines` / `net` nativo |
| **Transporte (gRPC / HTTP/2)** | `Tonic` + `Prost` (Protobuf) | `google.golang.org/grpc` + `protobuf` |
| **Seguridad (mTLS)** | `rustls` (TLS 1.3 obligatorio) | `crypto/tls` (TLS 1.3 obligatorio) |
| **Motor de Grafos** | `petgraph` (Tarjan nativo, sin GC) | Implementación propia o `gonum/graph` |
| **Runtime de Plugins (WASM)** | `wasmtime` (Component Model / WASI) | `wazero` (WASM puro en Go, sin CGO) |
| **Persistencia Local** | `SQLite` (snapshots) o `redb` | `SQLite` o `bbolt` |
| **Compilador de Config** | `serde` (YAML/JSON) -> `rkyv` / `bincode` | `gopkg.in/yaml.v3` -> `protobuf` |

*Nota de decisión:* **Rust** ofrece un consumo de memoria estrictamente predecible (sin pausas de *Garbage Collector*) y la integración más madura con `wasmtime`. **Go** acelera el desarrollo inicial y simplifica la compilación cruzada de binarios estáticos con `wazero`.

---

## 3. Componentes del Sistema

### 3.1. Compilador de Configuración (`cfgc`)
* **Entrada:** Archivos declarativos en **YAML** o **JSON** (nodos, umbrales de frontera, aristas estáticas del grafo y políticas de plugins).
* **Proceso:**
  1. Validación estricta de esquema y tipos.
  2. Detección temprana de inconsistencias en la topología estática.
  3. Compilación a un artefacto binario inmutable (con hash SHA-256) listo para distribuirse vía gRPC y cargarse en milisegundos sin *parsing* en tiempo de ejecución.

### 3.2. Agente Nativo de Frontera (`edge-agent`)
* **Binario único y ligero:** Sin dependencias externas.
* **Ring Buffer en RAM:** Retiene ventanas cortas de métricas locales (ej. últimos 5-15 minutos) para calcular estadísticas en vivo (medias móviles exponenciales, *Z-score*, tasas de error).
* **Motor de Eventos:** Solo emite mensajes gRPC cuando ocurre una transición de estado (`OK` -> `DEGRADED` -> `DOWN`), una anomalía o un cambio en el autodescubrimiento.
* **Ejecutor WASM y Autodescubrimiento:** Carga módulos `.wasm` firmados para recolectar métricas o inspeccionar conexiones activas (`/proc/net/tcp`, variables de entorno) y descubrir dependencias dinámicas.

### 3.3. Núcleo del Servidor (`core-server`)
* **Servidor gRPC sobre HTTP/2:** Gestiona *streams* bidireccionales persistentes con miles de agentes concurrentes.
  * *Upstream (Agente -> Núcleo):* Deltas de estado, descubrimientos topológicos y *heartbeats* ligeros.
  * *Downstream (Núcleo -> Agente):* Configuraciones compiladas, distribución de módulos `.wasm` y comandos de diagnóstico bajo demanda.
* **Gestor de Plugins del Núcleo:** Ejecuta módulos WASM para extender canales de notificación, transformadores de eventos o integraciones externas sin comprometer la estabilidad del proceso principal.

### 3.4. Motor de Grafos de Dependencias (`topology-engine`)
* **Estructura:** Grafo dirigido en memoria (lista de adyacencia) con aristas tipadas (`HARD_DEPENDS`, `SOFT_DEPENDS`, `REDUNDANT_GROUP`, `ROUTES_THROUGH`).
* **Fusión Híbrida:** Combina aristas estáticas (del compilador) con aristas dinámicas (descubiertas por los agentes, sujetas a un TTL).
* **Manejo de Ciclos:** Ejecuta el **algoritmo de Tarjan** ($O(V + E)$) ante cambios topológicos para colapsar Componentes Fuertemente Conexos (SCC) en supernodos, generando un **Grafo de Condensación (DAG)**.
* **Motor RCA (Análisis de Causa Raíz):** Aplica una ventana de correlación (*debounce* de 1-3 s) y recorre el DAG inversamente para suprimir alertas sintomáticas y aislar la causa raíz exacta.

### 3.5. Intérprete y Motor de Búsqueda (`query-engine`)
* **DSL propio:** Intérprete ligero para consultas *ad-hoc* sobre el estado actual, metadatos de nodos y caminos del grafo (ej. `FIND nodes WHERE state == "DOWN" AND impact_count > 10`).
* **Índices Invertidos en Memoria:** Búsquedas en milisegundos por etiquetas, subredes, servicios o relaciones transitivas.

### 3.6. Capa MCP (`mcp-gateway`)
Expone el núcleo como un servidor **Model Context Protocol** (sobre `stdio` o `SSE/HTTP2`):
* **Resources:** `topology://graph/current`, `state://incidents/active`, `node://{id}/summary`.
* **Tools:** `query_infrastructure(dsl)`, `trace_root_cause(node_id)`, `trigger_edge_diagnostic(node_id, plugin_name)`.

---

## 4. Arquitectura de Plugins Pre-compilados (WASM Obligatorio)
Se descarta la carga de librerías nativas (`.so`/`.dll`) para garantizar estabilidad, portabilidad y aislamiento total de memoria:
1. **Estándar:** Módulos **WebAssembly (WASM)** compilados bajo el *Component Model* (interfaces WIT). Pueden escribirse en Rust, Go, C o AssemblyScript.
2. **Aislamiento (*Sandbox*):** Cada plugin corre con límites estrictos de memoria RAM, cuota de CPU (*fuel metering*) y permisos granulares de WASI (sin acceso arbitrario al sistema de archivos ni a la red salvo los *capabilities* explícitos).
3. **Ciclo de Vida:** `init(config_bytes)` -> `collect(context)` -> `analyze(window_buffer)` -> `emit_delta()`.
4. **Integridad Criptográfica:** Todo módulo `.wasm` debe distribuirse acompañado de una firma **Ed25519**. Tanto el núcleo como el agente rechazan la carga de cualquier plugin cuya firma no valide contra la llave pública embebida.

---

## 5. Seguridad de Transporte (mTLS y gRPC)
* **gRPC sobre HTTP/2:** Contrato estricto definido en Protobuf v3, aprovechando compresión de cabeceras (HPACK), multiplexación en una sola conexión TCP y *streaming* bidireccional.
* **mTLS Obligatorio (TLS 1.3):**
  * Ningún agente puede abrir un *stream* gRPC sin presentar un certificado X.509 de cliente válido, emitido por la Autoridad Certificadora (CA) interna del sistema.
  * La identidad del nodo (`node_id`) se extrae del *Subject Alternative Name (SAN)* del certificado, impidiendo la suplantación de identidad entre agentes.
  * Rotación automatizada de certificados de corta duración y lista de revocación (CRL/OCSP) verificada al establecer la conexión.

---

## 6. Control de Flujo: Backpressure y Jitter Obligatorios
Para evitar que picos de incidentes o reinicios del servidor derriben la infraestructura de monitoreo:

### 6.1. Control de Backpressure
* **Nivel de Transporte (HTTP/2 Flow Control):** Se aprovechan las ventanas de flujo nativas de HTTP/2 y gRPC para frenar la lectura en el *socket* cuando el núcleo alcanza su umbral de procesamiento.
* **Nivel de Aplicación (Colas Acotadas):** Todos los canales internos entre la recepción gRPC, el motor de grafos y la persistencia usan **colas acotadas (*bounded channels*)**.
* **Degradación Elegante en el Agente:** Si el núcleo señala saturación (`RESOURCE_EXHAUSTED` o ventana cerrada), el agente:
  1. Retiene las transiciones críticas (`DOWN`, `ROOT_CAUSE`) en su *ring buffer* local.
  2. Descarta o compacta eventos de baja prioridad (ej. *heartbeats* o telemetría informativa) hasta que el canal se libere.

### 6.2. Reconexión con Exponential Backoff + Full Jitter
* Ante cualquier desconexión o reinicio del núcleo, los agentes **tienen prohibido reconectar de forma inmediata o a intervalos fijos**.
* Deben aplicar **Exponential Backoff con Full Jitter**:
  * $\text{espera} = \text{random}(0, \min(\text{cap}, \text{base} \times 2^{\text{intento}}))$
  * Parámetros sugeridos: `base = 1s`, `cap = 60s`.
* Esto distribuye uniformemente la carga de *handshakes* mTLS y la resincronización de estados cuando miles de agentes regresan al mismo tiempo.

### 6.3. Recuperación de Estado
* El núcleo guarda *snapshots* periódicos del grafo y de los incidentes activos en SQLite para recuperarse en segundos tras un reinicio sin esperar a que todos los agentes reporten de nuevo.

---

## 7. Estructura Sugerida del Repositorio
* `/cmd/core-server` — Punto de entrada del servidor gRPC (HTTP/2) y MCP.
* `/cmd/edge-agent` — Punto de entrada del agente nativo.
* `/cmd/cfgc` — Compilador CLI de archivos YAML/JSON.
* `/proto/` — Definiciones `.proto` de los servicios gRPC y mensajes de estado.
* `/internal/transport` — Configuración mTLS (TLS 1.3), *interceptors* de gRPC, *backpressure* y *jitter*.
* `/internal/graph` — Motor de dependencias, algoritmo de Tarjan (SCC) y lógica RCA.
* `/internal/query` — Lexer, parser e intérprete del motor de búsqueda.
* `/internal/wasm` — Runtime WASM (`wasmtime` / `wazero`), límites de recursos y verificación Ed25519.
* `/plugins/wit` — Interfaces WIT y SDK para compilar plugins externos.
