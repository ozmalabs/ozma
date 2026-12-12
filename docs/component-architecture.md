# Controller Kernel-Style Component Architecture

The Ozma Controller separates a small, stable **core** from dynamically loadable **components** modeled after Linux kernel modules (`insmod`, `rmmod`, `lsmod`, `modinfo`). Components can be loaded, inspected, hot-updated, and unloaded at runtime without restarting the FastAPI application or interrupting `core_boot_id`.

## 1. Core Stability & Versioned ABI

- **`CORE_ABI_VERSION` (`1`)**: Integer ABI contract between the Controller core and loadable components. A component's `manifest.json` must declare an exact `core_abi` match; mismatches are rejected before any code is executed.
- **`CORE_VERSION` (`"0.1.0"`)**: Semantic version of the Controller core. Components may optionally bound compatibility with `core_version_min` and `core_version_max`.
- **`core_boot_id`**: A UUID generated once when `ComponentManager` initializes. Loading, hot-updating, or unloading components never mutates `core_boot_id`, proving that the core process did not restart.

## 2. Component Manifest (`manifest.json`)

Every component directory contains a `manifest.json` and a Python entrypoint:

```json
{
  "id": "acme-telemetry",
  "version": "1.0.0",
  "core_abi": 1,
  "core_version_min": "0.1.0",
  "core_version_max": "0.9.0",
  "origin": "third-party",
  "publisher": "Acme Corp",
  "capabilities": ["metrics.read"],
  "requires": [{"id": "base-bus", "min_version": "1.0.0"}],
  "entrypoint": "component.py",
  "sha256": "<64-hex-sha256-of-entrypoint>"
}
```

### Lifecycle Hooks

The entrypoint module must define:

- `register(ctx: ComponentContext)`: Registers HTTP routes on `ctx.router` (`APIRouter`) and/or named capability handlers via `ctx.register_capability(name, handler)`.
- `health_check(ctx: ComponentContext) -> bool` *(optional)*: Verified during load and hot-update staging; returning `False` or raising aborts activation.
- `unregister(ctx: ComponentContext)` *(optional)*: Called on unload and after a hot-update swaps to the newer version.

## 3. Third-Party Trust & Isolation

`ComponentPolicy` governs admission of `"in-tree"` vs `"third-party"` components:

- **`allow_third_party`**: Globally enables or disables loading `"third-party"` components.
- **`require_sha256_for_third_party`**: Requires a valid `sha256` digest in `manifest.json` matching the entrypoint file's SHA-256 hash on disk. Any tampering fails integrity verification before `exec_module`.
- **`allowed_third_party_capabilities`**: Optional `frozenset[str]` allowlist restricting which capabilities third-party components may request.
- **Path-traversal guard**: Entrypoint paths are resolved and verified to remain inside `component_dir`.
- **Namespace isolation**: Each component load or staged update is imported via `importlib.util.spec_from_file_location` under a unique, generation-tagged module name in `sys.modules` and cleaned up on unload or rollback.

## 4. Dynamic Load, Dependency Refcounting, and Unload

- **`load_component` (`insmod`)**: Validates manifest, ABI, policy/SHA-256, and `requires` dependencies (ensuring each dependency is loaded and satisfies `min_version`), stages the module, and increments each dependency's `refcount`.
- **`unload_component` (`rmmod`)**: Rejects with `ComponentInUseError` (HTTP `409`) while `refcount > 0`. Once all dependents are unloaded, calls `unregister(ctx)`, removes the module, and decrements dependency `refcount`s.
- **`list_components` (`lsmod`)** and **`get_component` (`modinfo`)**: Inspect active components, versions, generations, `refcount`s, and dependents.

## 5. Hot-Update with Atomic Swap & Rollback

`update_component` upgrades a live component (e.g. `1.0.0` -> `1.1.0`) without restarting the core:

1. **Validate**: Checks matching `id`, ABI/version bounds, policy/SHA-256, `requires`, and ensures existing dependents' `min_version` constraints remain satisfied.
2. **Stage**: Loads the new version into a fresh isolated module namespace, creates a new `ComponentContext` and `APIRouter`, runs `register(new_ctx)`, mounts `new_ctx.router` into a new per-component ASGI sub-app, and runs `health_check(new_ctx)`.
3. **Rollback on failure**: If any staging, `register`, or `health_check` step fails, the staged module is cleaned up and the previously active version remains untouched and serving traffic.
4. **Atomic swap**: Under `ComponentManager._lock`, the active component entry and ASGI sub-app are swapped to the new generation, dependency refcounts are reconciled, and `unregister(old_ctx)` tears down the old version.

## 6. Live HTTP Dispatch & REST API

Each component's `APIRouter` is mounted inside an isolated per-version `FastAPI` sub-app rather than mutating the core app's route table. `dispatch_http` forwards requests arriving at `/api/v1/components/ext/{component_id}/{subpath:path}` directly to the currently active version's sub-app over ASGI.

| Endpoint | Operation | Description |
| --- | --- | --- |
| `GET /api/v1/components` | `lsmod` | List loaded components and `core_boot_id` |
| `GET /api/v1/components/{component_id}` | `modinfo` | Inspect a loaded component |
| `POST /api/v1/components/load` | `insmod` | Load component from `{"path": "..."}` |
| `POST /api/v1/components/{component_id}/update` | hot-update | Hot-update from `{"path": "..."}` with rollback |
| `POST /api/v1/components/{component_id}/unload` | `rmmod` | Unload component (`409` if `refcount > 0`) |
| `GET/POST/PUT/DELETE /api/v1/components/ext/{component_id}/{subpath}` | dispatch | Forward live HTTP traffic to active component version |

## W1 dispatch and component lifetime

Import a disposable socket-activated service with one supported operation.
Round-trip its native descriptor, identify unsupported fields, then bind one
authorized request to a lease and component generation. Share a fixture between
direct and proxied invocation.

Reload while a call is active. Drain or explicitly cancel it, fence late
completion from the previous generation and reconcile an uncertain result before
any retry. Verify one effective owner and no leaked sockets or tasks. Compare
cold activation with warm dispatch and idle resource cost.
