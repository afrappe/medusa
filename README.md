# Medusa — Motor de Observabilidad de Frontera y Topología

**Medusa** es un sistema distribuido de observabilidad, topología en tiempo real y análisis de causa raíz (RCA) diseñado para **eliminar el almacenamiento masivo de series temporales crudas (Cero TSDB)**.

En lugar de enviar millones de métricas crudas hacia una base de datos central, los agentes nativos en la frontera (*Edge*) mantienen un *ring buffer* acotado en RAM, ejecutan plugins **WebAssembly (WASM Component Model)** firmados criptográficamente y transmiten únicamente **transiciones de estado**, **resúmenes estadísticos** y **aristas topológicas** sobre **gRPC (HTTP/2) con mTLS obligatorio (TLS 1.3)**. El núcleo mantiene el grafo de dependencias en memoria, resuelve ciclos mediante el algoritmo de Tarjan, aísla la causa raíz exacta y expone toda la operación vía **DSL de consultas**, **Model Context Protocol (MCP)** y una **consola web desacoplada con mapas 2D WebGL**.

---

## Arquitectura General

```mermaid
flowchart LR
    subgraph Edge["Frontera (edge-agent)"]
        WASM["Plugins WASM (Component Model)\nEd25519 + Fuel Metering"]
        RB["Ring Buffer acotado en RAM\n(Cero TSDB)"]
        WASM <--> RB
    end

    subgraph Core["Núcleo (core-server)"]
        GRPC["Servidor gRPC HTTP/2\nmTLS TLS 1.3 + Backpressure"]
        TOPO["Motor de Topología\nStableDiGraph + Tarjan SCC + RCA"]
        QRY["Intérprete DSL\nÍndices Invertidos O(1)"]
        MCP["Gateway MCP\nJSON-RPC 2.0 (stdio)"]
        HTTP["API HTTP + SSE\nAxum + Broadcast Acotado"]
        GRPC --> TOPO
        TOPO --> QRY
        TOPO --> MCP
        TOPO --> HTTP
        QRY --> MCP
        QRY --> HTTP
    end

    subgraph UI["Consola Web (ui/)"]
        SHELL["Cascarón React + Zustand\nBúsqueda DSL + Panel RCA"]
        MAP["Plugin WebGL desacoplado\nDeck.gl + MapLibre GL JS"]
        SHELL -. "imperativo (highlight/select)" .-> MAP
    end

    Edge -- "gRPC Stream Bidireccional\n(AgentHello, StateDelta, Discovery, Diagnostics)" --> GRPC
    HTTP -- "SSE /api/v1/stream/deltas\n(Backoff + Full Jitter)" --> MAP
    HTTP -- "REST Snapshot & DSL Query" --> SHELL
```

---

## Principios y Capacidades Clave

* **Cero TSDB:** Nunca se persisten series temporales crudas. Solo se retienen ventanas acotadas en RAM en el agente y se propagan deltas de estado y resúmenes estadísticos.
* **mTLS Obligatorio (TLS 1.3 puro con `rustls`):** Sin dependencias de OpenSSL en Rust. Cada agente se autentica con certificado X.509 emitido por la CA interna y su identidad (`node_id`) se extrae exclusivamente del *Subject Alternative Name (SAN)*.
* **Resiliencia Activa:** Canales estrictamente acotados (`tokio::sync::mpsc::channel` y `broadcast::channel`, cero canales ilimitados), señalización `BackpressureControl` al superar el 80 % de saturación y reconexión con **Exponential Backoff + Full Jitter** (`random(0..=min(cap, base * 2^intento))`).
* **Topología Híbrida y RCA Matemático (`crates/topology`):**
  * Fusión de aristas estáticas (compiladas) y dinámicas (descubiertas por agentes con TTL y purga periódica), donde las aristas estáticas nunca son sobrescritas por dinámicas.
  * Resolución de ciclos recursivos con **Tarjan SCC** (`petgraph::algo::tarjan_scc`) colapsados en un **DAG de condensación** cacheado de forma perezosa.
  * Supresión de síntomas transitivos sobre `HardDepends` y `RoutesThrough`, soporte para `RedundantGroup` (solo propaga si todos los destinos del grupo caen) y ventana de correlación (*debounce*) para transiciones fuera de orden.
* **Configuración Compilada y Firma Ed25519 (`crates/cfgc`):** Valida esquemas declarativos YAML/JSON y consistencia estática, compila a artefactos binarios inmutables (`bincode`) con digest `SHA-256` determinístico, y gestiona llaves y firmas Ed25519 para módulos `.wasm`.
* **Plugins WASM Aislados (`crates/edge-agent` + `plugins/icmp-probe`):** Verificación estricta de firma **Ed25519** antes de tocar `wasmtime`, *fuel metering* obligatorio contra bucles infinitos, límites de memoria lineal (`StoreLimitsBuilder`) y contexto WASI sin capacidades. Incluye el plugin `icmp-probe` (patrón *Vantage Point* para sondeo ICMP remoto).
* **Intérprete DSL en Memoria (`crates/query`):** Lexer, parser recursivo descendente con reportes de error por línea/columna, límites de recursión y resultados, e índices invertidos por `state` y `label.<clave>` en O(1).
* **Gateway MCP (`crates/mcp`):** Servidor JSON-RPC 2.0 compatible con Model Context Protocol (`--mcp-stdio`, redirigiendo todos los logs de `tracing` a `stderr`) con *Resources* y *Tools* operativos, incluyendo ejecución remota de diagnósticos WASM sobre mTLS con *timeout* estricto.
* **Consola Web Desacoplada (`ui/`):** React + Vite + TypeScript (`strict: true`, cero `any`) + Tailwind CSS + Zustand solo para el cascarón. Los deltas SSE fluyen de forma imperativa al lienzo WebGL (`ui/plugins/geo-map-2d`, construido con **Deck.gl** y **MapLibre GL JS** y compilable como módulo ES independiente), con liberación explícita de recursos WebGL en `unmount()`.

---

## Estructura del Repositorio

```text
medusa/
├── Architecture.md                 # Documento maestro de arquitectura
├── AGENTS.md                       # Reglas innegociables de ingeniería (Rust + UI)
├── Makefile                        # Flujos de build, certificados, lint, pruebas y ejecución
├── proto/
│   └── telemetry.proto             # Contrato gRPC (HTTP/2) Protobuf v3
├── plugins/
│   ├── wit/edge-plugin.wit         # Contrato WIT (Component Model) para plugins WASM
│   └── icmp-probe/                 # Plugin pre-compilable a wasm32-wasip2 (Vantage Point ICMP)
├── examples/
│   └── vantage-point.yaml          # Configuración declarativa de ejemplo con coordenadas 2D
├── scripts/
│   └── gen-dev-certs.sh            # Generador reproducible de CA y certificados mTLS en .dev-certs/
├── crates/
│   ├── proto/                      # Stubs Rust generados con tonic-build
│   ├── topology/                   # Grafo StableDiGraph, TTL, Tarjan SCC, RCA y debounce
│   ├── query/                      # Lexer, parser, AST, índices invertidos y evaluador DSL
│   ├── mcp/                        # Servidor JSON-RPC 2.0 MCP (Resources & Tools)
│   ├── cfgc/                       # Compilador YAML/JSON -> binario + keygen/sign/verify Ed25519
│   ├── core-server/                # Servidor gRPC mTLS, motor de topología, HTTP/SSE y MCP
│   └── edge-agent/                 # Agente de frontera, ring buffer, runtime Wasmtime y backoff
└── ui/
    ├── src/                        # Cascarón React (DslSearchBar, RcaInspectorPanel, PluginHost)
    └── plugins/geo-map-2d/         # Plugin desacoplado 2D con Deck.gl + MapLibre GL JS
```

---

## Consultas DSL Soportadas (`crates/query`)

```text
FIND nodes WHERE state == "DOWN" AND impact_count > 1 LIMIT 50
FIND nodes WHERE (state == "DOWN" OR state == "DEGRADED") AND label.site == "dc-cdmx-01"
FIND nodes WHERE in_cycle == true
FIND impacted BY "gw-core-01"
FIND path FROM "agent-01" TO "fw-edge-01"
FIND root_causes
```

---

## API HTTP/SSE y Capacidades MCP

### Endpoints HTTP/SSE (`core-server`, por defecto `127.0.0.1:8080`)
* `GET /api/v1/topology/snapshot` — Snapshot JSON de nodos, estados, coordenadas `SpatialPosition`, aristas, supernodos SCC y reporte RCA vigente.
* `GET /api/v1/stream/deltas` — Stream **SSE** en vivo (`state_delta`, `topology_updated`, `rca_report`, `resync_required` y *keep-alive*).
* `POST /api/v1/query` — Ejecuta `{ "dsl": "..." }` y devuelve resultados en JSON o error `400` con `line` y `column`.

### Protocolo MCP (`core-server --mcp-stdio`)
* **Resources:**
  * `topology://graph/current`
  * `state://incidents/active`
  * `node://{id}/summary`
* **Tools:**
  * `query_infrastructure(dsl)`
  * `trace_root_cause(node_id)`
  * `trigger_edge_diagnostic(node_id, plugin_name, args_json?)`

---

## Inicio Rápido

### Requisitos previos
* Rust estable (`cargo`, `rustfmt`, `clippy`) y target `wasm32-wasip2` (`rustup target add wasm32-wasip2`)
* `protoc` (`protobuf-compiler`) y `openssl`
* Node.js 22+ y `npm` (para la consola `ui/`)

### 1. Generar certificados mTLS y compilar configuración / plugin WASM
```bash
make certs
make compile-config
make build-wasm-sample
make sign-wasm
```

### 2. Ejecutar el servidor, el agente y la consola web
En terminales separadas:
```bash
# Servidor gRPC mTLS (127.0.0.1:50051) + API HTTP/SSE (127.0.0.1:8080)
make run-server

# Agente de frontera conectado vía mTLS (agent-01)
make run-agent

# Instalar dependencias y levantar consola web en http://localhost:5173
make ui-install
make run-ui
```

Para ejecutar el núcleo como servidor **MCP sobre `stdio`** (con logs redirigidos exclusivamente a `stderr`):
```bash
make run-mcp
```

---

## Verificación y Compuertas de Calidad

```bash
# Backend Rust
make lint          # cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings
make test          # cargo test --workspace
make test-query    # cargo test -p query

# Frontend & Plugin UI
make ui-typecheck  # tsc --noEmit (strict: true, cero any)
make ui-lint       # eslint . (strictTypeChecked)
make ui-test       # vitest run
make ui-build      # build de la consola + build ES independiente de geo-map-2d
```

---

## Documentación de Referencia

* [Architecture.md](Architecture.md) — Diseño detallado de componentes, seguridad y control de flujo.
* [AGENTS.md](AGENTS.md) — Reglas innegociables de ingeniería y compuertas de calidad.
* [proto/telemetry.proto](proto/telemetry.proto) — Esquema Protobuf v3 y servicio gRPC.
* [plugins/wit/edge-plugin.wit](plugins/wit/edge-plugin.wit) — Interfaz WIT del Component Model para plugins de frontera.
