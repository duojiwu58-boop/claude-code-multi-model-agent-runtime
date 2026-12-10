# Service source

| File | Responsibility |
| --- | --- |
| `runtime.rs`, `windows_service.rs` | Console and Windows Service startup, loopback binding, token loading and graceful shutdown |
| `core.rs`, `provider.rs` | Protocols, profile loading, credentials, upstream clients and atomic selection persistence |
| `native_forward.rs` | Production router, native path selection, local authentication, streaming HTTP and WebSocket relay |
| `admin.rs` | Health, status, profile selection, reload, native protocol probes and shutdown |
| `tests.rs` | Loopback and authorization tests, upstream URL construction and production-router regression tests |
