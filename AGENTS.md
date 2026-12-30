# AGENTS.md — Reglas Innegociables de Ingeniería (Rust + UI)

Este archivo define las restricciones estrictas para todos los agentes de código que trabajen en este repositorio. Toda contribución debe respetar `Architecture.md`, `proto/telemetry.proto` y `plugins/wit/edge-plugin.wit` como fuentes únicas de verdad.

## 1. Stack y Estructura del Repositorio
* **Backend y Agente (Rust — última versión estable, Edition 2021/2024):**
  * `crates/proto` — Stubs generados desde `proto/telemetry.proto` vía `tonic-build`.
  * `crates/core-server` — Servidor gRPC (HTTP/2), motor de grafos, intérprete, gateway MCP y stream SSE/WS para la UI.
  * `crates/edge-agent` — Agente nativo de frontera, *ring buffer* y runtime WASM.
  * `crates/cfgc` — Compilador CLI de configuración YAML/JSON a binario inmutable.
  * `crates/topology` — Motor de grafos en memoria (`petgraph`), Tarjan SCC y RCA.
* **Frontend / UI (`ui/` — React + Vite + TypeScript):**
  * **Core UI:** React 18/19, Vite, TypeScript (`strict: true`), Tailwind CSS y **Zustand** para estado ligero.
  * **Visualización 2D/3D:** **Deck.gl**, **MapLibre GL JS**, **Three.js** y **Konva/PixiJS** (para planos esquemáticos).
  * **Plugins de UI (`ui/plugins/`):** Módulos ES independientes compilados con Vite (`build.lib`) o Web Components.
* **Librerías Obligatorias en Rust:**
  * Async y Red: `tokio`, `tonic`, `prost`, `rustls` (evitar dependencias de OpenSSL del sistema).
  * Criptografía: `ed25519-dalek`, `sha2`.
  * Grafos: `petgraph`.
  * Plugins: `wasmtime` (Component Model / WIT).
  * Observabilidad interna: `tracing` y `tracing-subscriber` (prohibido usar `println!` en producción).

## 2. Reglas de Arquitectura Innegociables (Backend y Agente)
1. **Cero TSDB:** Nunca almacenar series temporales crudas. Solo se procesan ventanas en RAM (*ring buffer*) en el agente y se transmiten deltas de estado, resúmenes estadísticos y aristas topológicas.
2. **mTLS Obligatorio (TLS 1.3):**
   * Toda conexión gRPC debe exigir autenticación mutua (certificado de cliente firmado por la CA interna).
   * La identidad del agente (`node_id`) se extrae del *Subject Alternative Name (SAN)* del certificado X.509; nunca confiar en un ID enviado en texto plano en el payload.
   * Prohibido deshabilitar la validación de certificados en código de producción.
3. **Backpressure Estricto (Canales Acotados):**
   * **PROHIBIDO** el uso de `tokio::sync::mpsc::unbounded_channel`.
   * Toda comunicación interna entre tareas asíncronas debe usar canales acotados (`tokio::sync::mpsc::channel` con capacidad explícita).
   * Si la cola interna del servidor supera el umbral de saturación (ej. 80 %), se debe emitir un `BackpressureControl` por el *stream* gRPC hacia el agente.
4. **Reconexión con Exponential Backoff + Full Jitter:**
   * Los agentes tienen prohibido reconectar de forma inmediata o con intervalos fijos.
   * Fórmula obligatoria: `espera = random(0..=min(cap, base * 2^intento))`.
5. **Seguridad WASM (Hito 3+):**
   * Ningún módulo `.wasm` puede instanciarse sin verificar antes su firma **Ed25519** contra la llave pública embebida.
   * Todo plugin debe ejecutarse con límites estrictos de memoria y *fuel metering* activado en `wasmtime`.

## 3. Reglas de Arquitectura Innegociables (Frontend y Plugins de UI)
1. **Separación Cascarón vs. Lienzo:** React solo gestiona el layout, la barra de búsqueda DSL, el panel de RCA y la carga de plugins. Los mapas 2D/3D (**Deck.gl**, **Three.js**, **MapLibre**) deben recibir deltas del grafo de forma imperativa, evitando re-renders del Virtual DOM por cada evento de red.
2. **Contrato Agnóstico de Plugins de UI:**
   * Todo plugin de visualización debe implementar una interfaz TypeScript estricta (`mount(container, snapshot, callbacks)`, `onGraphDelta(deltas)`, `unmount()`).
   * Prohibido acoplar el ciclo de vida interno de un plugin al árbol de React del host.
3. **Gestión Obligatoria de Memoria WebGL:**
   * Todo plugin basado en **Deck.gl** o **Three.js** debe liberar explícitamente contextos WebGL, geometrías y texturas dentro de `unmount()` (`finalize()` / `dispose()`).
4. **Transporte hacia la UI:** La consola consume el estado vivo del `core-server` mediante **SSE (Server-Sent Events) sobre HTTP/2** o **WebSockets** con reconexión controlada (backoff + jitter).

## 4. Estándares de Código y Compuertas de Calidad
* **Rust:** Prohibido usar `.unwrap()` o `.expect()` fuera de `#[cfg(test)]`. Usar `thiserror` en librerías y `anyhow` en binarios.
* **TypeScript:** Prohibido el uso de `any` implícito o explícito; tipado estricto en los contratos de deltas y plugins.
* **Verificación obligatoria antes de cerrar cualquier tarea:**
  * Backend: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` y `cargo test --workspace`.
  * Frontend (cuando aplique): `npm run typecheck`, `npm run lint` y `npm run build`.
