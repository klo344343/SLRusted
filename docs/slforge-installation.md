# SLForge installation

The dedicated server creates `SLForge` under its selected AppData root,
including when SLForge is disabled.

```text
SLForge/
  slforge.toml
  plugins/{global,port}/
  modules/{global,port}/
  dependencies/{global,port}/
  configs/{global,port}/
  data/{global,port}/
  logs/{port}/
```

Build the existing .NET 8 host and set `enabled = true`, `host` and
`nethost` in `SLForge/slforge.toml`. The native hosting library is
`nethost.dll` on Windows and `libnethost.so` on Linux. The paths in this
file are relative to the SLForge directory. Explicit legacy `[slforge]`
fields in `slrusted.toml` keep their precedence and path interpretation.
Restart to switch layouts or enable the host. The disabled server starts
without .NET.

Put each managed plugin in its own child directory under `plugins/global`
or `plugins/<port>` with its DLL and `plugin.json`. The manifest
declares the plugin ID, entry assembly and type, SDK API version, optional
plugin dependencies and optional shared contract assemblies. The loader orders
components by declared plugin dependencies. Global scope wins duplicate IDs.
Modules implemented as managed SDK plugins follow the same manifest contract.

Managed assembly probing uses the package resolver and plugin directory.
Port-scoped plugins can also resolve assemblies from `dependencies/<port>`
and then `dependencies/global`. Global plugins use the global directory.
Use the same contents and identity wherever a shared contract is repeated.

The SDK exposes `ConfigurationDirectory` and `DataDirectory` for a scoped
plugin. `LoadOrCreateConfig<T>(defaults)` writes `settings.json` on
first use and then returns the existing operator settings. The existing
EventBus and lifecycle run on the server owner thread. SLForge components
run with the privileges of the dedicated-server process.

The `modules` directories reserve locations for out-of-tree Rust modules.
Built-in Rust modules still register through the existing GameApp and C
service ABI. Arbitrary DLL and SO discovery, dynamic native registration
and native hot unload are pending a versioned loader contract. No files
are fetched from the internet by SLForge.
