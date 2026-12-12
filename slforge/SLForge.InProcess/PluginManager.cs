using System.Reflection;
using System.Runtime.Loader;
using System.Security.Cryptography;
using System.Text.Json;
using SLForge.SDK;

namespace SLForge.InProcess;

sealed record Manifest(string Id, string EntryAssembly, string EntryType, int ApiVersion,
    string[]? Dependencies, string[]? SharedAssemblies);

sealed record Scope(string Plugins, string[] Dependencies, string Configs, string Data);

/// Runs only on the thread that created it. Plugin methods may not reenter lifecycle operations.
sealed unsafe class PluginManager : IDisposable
{
    static readonly JsonSerializerOptions JsonOptions = new() { PropertyNameCaseInsensitive = true };
    readonly int thread = Environment.CurrentManagedThreadId;
    readonly Dictionary<string, Scope> scopes = new(
        OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal);
    readonly Dictionary<string, Loaded> plugins = new(StringComparer.Ordinal);
    readonly Dictionary<Type, (Context Owner, object Value)> services = new();
    readonly Dictionary<(string Id, uint Version), (Context Owner, ISlForgeAbiService Service)> abiServices = new();
    readonly Dictionary<string, (Assembly Assembly, string Hash)> shared = new(StringComparer.OrdinalIgnoreCase);
    int dispatchDepth;
    IntPtr costContext;
    delegate* unmanaged[Cdecl]<IntPtr, byte*, int, byte*, int, ulong, void> costSink;
    internal string[] Ids => plugins.Keys.Order(StringComparer.Ordinal).ToArray();

    internal void SetCostSink(IntPtr context, delegate* unmanaged[Cdecl]<IntPtr, byte*, int, byte*, int, ulong, void> sink)
    {
        CheckThread();
        if (dispatchDepth != 0) throw new InvalidOperationException("Cost sink setup during a callback is not allowed");
        costContext = context;
        costSink = sink;
    }

    internal void ClearCostSink()
    {
        CheckThread();
        costContext = IntPtr.Zero;
        costSink = null;
    }

    void Measure(string id, string operation, long started)
    {
        var sink = costSink;
        if (sink == null) return;
        try
        {
            long elapsed = System.Diagnostics.Stopwatch.GetTimestamp() - started;
            ulong nanos = elapsed <= 0 ? 0 : (ulong)((elapsed * 1_000_000_000L) / System.Diagnostics.Stopwatch.Frequency);
            var pluginBytes = System.Text.Encoding.UTF8.GetBytes(id);
            var operationBytes = System.Text.Encoding.UTF8.GetBytes(operation);
            fixed (byte* plugin = pluginBytes, name = operationBytes)
                sink(costContext, plugin, pluginBytes.Length, name, operationBytes.Length, nanos);
        }
        catch { }
    }

    void CheckThread()
    {
        if (Environment.CurrentManagedThreadId != thread) throw new InvalidOperationException("SLForge is restricted to the server thread");
    }
    void CheckLifecycle()
    {
        CheckThread();
        if (dispatchDepth != 0) throw new InvalidOperationException("Lifecycle changes during a callback are not allowed");
    }

    // Mirrors slforge_inprocess::resources::is_valid_plugin_id: one short UTF-8 token.
    static bool IsValidId(string? id)
    {
        if (string.IsNullOrEmpty(id) || id is "." or "..") return false;
        if (System.Text.Encoding.UTF8.GetByteCount(id) > 128) return false;
        foreach (var character in id)
        {
            if (char.IsWhiteSpace(character) || char.IsControl(character) || character is '/' or '\\') return false;
        }
        return true;
    }

    static Manifest ReadManifest(string directory)
    {
        var manifest = JsonSerializer.Deserialize<Manifest>(
            File.ReadAllText(Path.Combine(directory, "plugin.json")), JsonOptions)
            ?? throw new InvalidDataException("Empty manifest");
        if (!IsValidId(manifest.Id) || string.IsNullOrWhiteSpace(manifest.EntryAssembly) || string.IsNullOrWhiteSpace(manifest.EntryType))
            throw new InvalidDataException("Invalid manifest");
        return manifest;
    }

    internal void LoadScopes(string json)
    {
        CheckLifecycle();
        var configured = JsonSerializer.Deserialize<Scope[]>(json, JsonOptions)
            ?? throw new InvalidDataException("Missing SLForge scopes");
        foreach (var scope in configured) scopes.TryAdd(Path.GetFullPath(scope.Plugins), scope);
        var pending = new Dictionary<string, (string Dir, Manifest Manifest)>(StringComparer.Ordinal);
        foreach (var root in scopes.Keys)
        {
            if (!Directory.Exists(root)) continue;
            try
            {
                foreach (var directory in Directory.GetDirectories(root).Order(StringComparer.Ordinal))
                {
                    if (!File.Exists(Path.Combine(directory, "plugin.json"))) continue;
                    try
                    {
                        if (new DirectoryInfo(directory).ResolveLinkTarget(false) is not null)
                            throw new InvalidDataException("Plugin directory must be a direct child of its scope");
                        var manifest = ReadManifest(directory);
                        if (!pending.TryAdd(manifest.Id, (directory, manifest)))
                            throw new InvalidDataException($"Duplicate plugin ID {manifest.Id}");
                    }
                    catch (Exception error) { Console.Error.WriteLine($"SLForge discovery {directory}: {error.Message}"); }
                }
            }
            catch (Exception error) { Console.Error.WriteLine($"SLForge discovery {root}: {error.Message}"); }
        }
        while (pending.Count != 0)
        {
            var ready = pending.FirstOrDefault(item =>
                (item.Value.Manifest.Dependencies ?? []).All(plugins.ContainsKey));
            if (ready.Key is null)
            {
                foreach (var (id, item) in pending)
                    Console.Error.WriteLine($"SLForge loading {id}: missing or cyclic dependencies ({string.Join(", ", item.Manifest.Dependencies ?? [])})");
                break;
            }
            pending.Remove(ready.Key);
            try { Load(ready.Value.Dir); }
            catch (Exception error) { Console.Error.WriteLine($"SLForge loading {ready.Key}: {error}"); }
        }
    }

    internal void Load(string directory)
    {
        CheckLifecycle();
        var dir = Path.TrimEndingDirectorySeparator(Path.GetFullPath(directory));
        var manifest = ReadManifest(dir);
        if (manifest.ApiVersion != 1 || plugins.ContainsKey(manifest.Id)) throw new InvalidOperationException("Unsupported API version or duplicate ID");
        var dependencies = manifest.Dependencies ?? [];
        foreach (var id in dependencies) if (!plugins.ContainsKey(id)) throw new InvalidOperationException($"Missing plugin dependency: {id}");
        if (!IsDllName(manifest.EntryAssembly)) throw new InvalidDataException("Entry assembly must be a DLL file name");
        var path = Path.Combine(dir, manifest.EntryAssembly);
        scopes.TryGetValue(Path.GetDirectoryName(dir)!, out var installation);
        var dependencyDirectories = installation?.Dependencies ?? [];
        var context = new PluginLoadContext(path, LoadShared(dir, dependencyDirectories, manifest.SharedAssemblies ?? []), dependencyDirectories);
        Plugin? plugin = null;
        Context? scope = null;
        try
        {
            var assembly = context.LoadFromAssemblyPath(path);
            var type = assembly.GetType(manifest.EntryType, throwOnError: true)!;
            plugin = Activator.CreateInstance(type) as Plugin ?? throw new InvalidDataException("Entry type is not an SDK plugin");
            scope = new Context(this, manifest.Id, plugin is SLForgeModule);
            plugin.Context = scope;
            if (installation is not null)
            {
                var name = Path.GetFileName(dir);
                plugin.ConfigurationDirectory = Path.GetFullPath(Path.Combine(installation.Configs, name));
                plugin.DataDirectory = Path.GetFullPath(Path.Combine(installation.Data, name));
            }
            scope.Registering = true;
            try { plugin.OnEnabled(); } finally { scope.Registering = false; }
            plugins.Add(manifest.Id, new Loaded(context, plugin, scope, dependencies, dir));
        }
        catch
        {
            if (plugin is not null) try { plugin.OnDisabled(); } catch { }
            if (scope is not null) Remove(scope);
            context.Unload();
            throw;
        }
    }

    internal void Unload(string id)
    {
        CheckLifecycle();
        var dependent = plugins.FirstOrDefault(p => p.Value.Dependencies.Contains(id, StringComparer.Ordinal)).Key;
        if (dependent is not null) throw new InvalidOperationException($"Plugin {dependent} depends on {id}");
        if (!plugins.Remove(id, out var item)) throw new KeyNotFoundException("Plugin is not loaded");
        try { item.Instance.OnDisabled(); }
        finally { Remove(item.Scope); item.Context.Unload(); }
    }

    internal void Reload(string id)
    {
        CheckLifecycle();
        if (!plugins.TryGetValue(id, out var item)) throw new KeyNotFoundException("Plugin is not loaded");
        var directory = item.Directory;
        Unload(id);
        Load(directory);
    }

    internal void Connection(int kind, int connectionId)
    {
        CheckThread();
        dispatchDepth++;
        try
        {
            var value = new ConnectionEvent(connectionId);
            foreach (var id in Ids)
            {
                var started = System.Diagnostics.Stopwatch.GetTimestamp();
                try
                {
                    var plugin = plugins[id].Instance;
                    if (kind == 1) plugin.OnConnectionOpened(value);
                    else if (kind == 2) plugin.OnConnectionClosed(value);
                    else throw new ArgumentOutOfRangeException(nameof(kind));
                }
                catch (Exception error) { Console.Error.WriteLine($"Plugin {id} connection event: {error}"); }
                finally { Measure(id, kind == 1 ? "connection_opened" : "connection_closed", started); }
            }
        }
        finally { dispatchDepth--; }
    }

    internal void ConnectionOpening(ref NativeConnectionOpening value)
    {
        CheckThread();
        dispatchDepth++;
        try
        {
            var staged = value;
            foreach (var id in Ids)
            {
                var args = new ConnectionOpeningEvent(staged.ConnectionId, staged.Cancelled != 0);
                var started = System.Diagnostics.Stopwatch.GetTimestamp();
                try
                {
                    plugins[id].Instance.OnConnectionOpening(args);
                    staged.Cancelled = args.IsCancelled ? 1 : 0;
                }
                catch (Exception error) { Console.Error.WriteLine($"Plugin {id} connection opening: {error}"); }
                finally { Measure(id, "connection_opening", started); }
            }
            value = staged;
        }
        finally { dispatchDepth--; }
    }

    internal void Player(int kind, int connection, uint netId, int playerId)
    {
        CheckThread();
        dispatchDepth++;
        try
        {
            var value = new PlayerEvent(connection, netId, playerId);
            foreach (var id in Ids)
            {
                var started = System.Diagnostics.Stopwatch.GetTimestamp();
                try
                {
                    var plugin = plugins[id].Instance;
                    if (kind == 1) plugin.OnPlayerAdded(value);
                    else if (kind == 2) plugin.OnPlayerJoined(value);
                    else if (kind == 3) plugin.OnPlayerLeaving(value);
                    else throw new ArgumentOutOfRangeException(nameof(kind));
                }
                catch (Exception error) { Console.Error.WriteLine($"Plugin {id} player event: {error}"); }
                finally { Measure(id, kind switch { 1 => "player_added", 2 => "player_joined", 3 => "player_leaving", _ => "player_event" }, started); }
            }
        }
        finally { dispatchDepth--; }
    }

    internal void Damage(ref NativeDamage value)
    {
        CheckThread();
        dispatchDepth++;
        try
        {
            var staged = value;
            foreach (var id in Ids)
            {
                var args = new BeforeDamageEvent(staged.Victim, staged.HasAttacker != 0 ? staged.Attacker : null, staged.Damage, staged.Cancelled != 0);
                var started = System.Diagnostics.Stopwatch.GetTimestamp();
                try
                {
                    plugins[id].Instance.OnBeforeDamage(args);
                    if (!double.IsFinite(args.Damage) || args.Damage < 0 || args.Damage > BeforeDamageEvent.MaxDamage)
                        throw new ArgumentOutOfRangeException(nameof(args.Damage), "Invalid damage value");
                    staged.Damage = args.Damage;
                    staged.Cancelled = args.IsCancelled ? 1 : 0;
                }
                catch (Exception error) { Console.Error.WriteLine($"Plugin {id} damage event: {error}"); }
                finally { Measure(id, "before_damage", started); }
            }
            value = staged;
        }
        finally { dispatchDepth--; }
    }

    void Remove(Context scope)
    {
        scope.Active = false;
        foreach (var type in services.Where(p => p.Value.Owner == scope).Select(p => p.Key).ToArray()) services.Remove(type);
        foreach (var key in abiServices.Where(p => p.Value.Owner == scope).Select(p => p.Key).ToArray()) abiServices.Remove(key);
    }

    internal byte[] CallAbiService(string serviceId, uint version, string method, ReadOnlySpan<byte> args)
    {
        CheckThread();
        if (!abiServices.TryGetValue((serviceId, version), out var entry) || !entry.Owner.Active)
            throw new KeyNotFoundException("service not found");
        var started = System.Diagnostics.Stopwatch.GetTimestamp();
        try { return entry.Service.Call(method, args); }
        finally { Measure(entry.Owner.Id, "abi_service", started); }
    }

    internal static bool IsDllName(string file) =>
        file.IndexOfAny(['/', '\\', ':']) < 0 && file.EndsWith(".dll", StringComparison.OrdinalIgnoreCase);

    Dictionary<string, Assembly> LoadShared(string dir, string[] dependencies, string[] files)
    {
        var result = new Dictionary<string, Assembly>(StringComparer.OrdinalIgnoreCase);
        foreach (var file in files)
        {
            if (!IsDllName(file)) throw new InvalidDataException("Invalid shared assembly file");
            var path = new[] { dir }.Concat(dependencies).Select(root => Path.GetFullPath(Path.Combine(root, file)))
                .FirstOrDefault(File.Exists) ?? throw new FileNotFoundException("Shared assembly is missing", file);
            var name = AssemblyName.GetAssemblyName(path);
            if (name.Name is null || name.Name == typeof(Plugin).Assembly.GetName().Name) throw new InvalidDataException("Invalid shared assembly identity");
            var hash = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)));
            if (!shared.TryGetValue(name.Name, out var current))
            {
                var alc = AssemblyLoadContext.GetLoadContext(typeof(Plugin).Assembly)
                    ?? AssemblyLoadContext.Default;
                current = (alc.LoadFromAssemblyPath(path), hash);
                shared.Add(name.Name, current);
            }
            if (current.Hash != hash || !StringComparer.OrdinalIgnoreCase.Equals(current.Assembly.GetName().FullName, name.FullName)) throw new InvalidDataException("Conflicting shared assembly");
            result.Add(name.Name, current.Assembly);
        }
        return result;
    }

    public void Dispose()
    {
        CheckLifecycle();
        while (plugins.Count != 0)
        {
            var id = Ids.FirstOrDefault(candidate => !plugins.Any(p => p.Value.Dependencies.Contains(candidate, StringComparer.Ordinal)));
            if (id is null) throw new InvalidOperationException("Cyclic dependencies");
            try { Unload(id); } catch (Exception error) { Console.Error.WriteLine(error); }
        }
    }

    sealed class Context(PluginManager host, string id, bool isModule) : IModuleContext, IServiceAccess
    {
        internal string Id => id;
        internal bool Active = true;
        internal bool Registering;
        public IServiceAccess Services => this;
        public void Register<T>(T service) where T : class
        {
            host.CheckThread();
            ArgumentNullException.ThrowIfNull(service);
            if (!Active || !isModule || !Registering) throw new InvalidOperationException("Services can only be registered during module startup");
            if (service is ISlForgeAbiService abi)
            {
                if (string.IsNullOrWhiteSpace(abi.ServiceId) || abi.Version == 0)
                    throw new InvalidDataException("Invalid ABI service identity");
                if (host.abiServices.ContainsKey((abi.ServiceId, abi.Version)))
                    throw new InvalidOperationException("Service already registered");
            }
            if (!host.services.TryAdd(typeof(T), (this, service))) throw new InvalidOperationException("Service already registered");
            if (service is ISlForgeAbiService abi2)
                host.abiServices[(abi2.ServiceId, abi2.Version)] = (this, abi2);
        }
        public T Get<T>() where T : class
        {
            host.CheckThread();
            if (!Active) throw new ObjectDisposedException(id);
            if (host.services.TryGetValue(typeof(T), out var service) && service.Owner.Active) return (T)service.Value;
            if (Attribute.IsDefined(typeof(T), typeof(SlForgeServiceAttribute)))
            {
                var proxy = Activator.CreateInstance(typeof(T)) as T
                    ?? throw new InvalidOperationException("Invalid generated service proxy");
                return proxy;
            }
            throw new KeyNotFoundException($"Service {typeof(T).FullName} is not registered");
        }
    }

    sealed record Loaded(PluginLoadContext Context, Plugin Instance, Context Scope, string[] Dependencies, string Directory);
}

sealed class PluginLoadContext(string assembly, Dictionary<string, Assembly> shared, string[] dependencies) : AssemblyLoadContext(isCollectible: true)
{
    readonly AssemblyDependencyResolver resolver = new(assembly);
    readonly string directory = Path.GetDirectoryName(assembly)!;
    protected override Assembly? Load(AssemblyName name)
    {
        if (name.Name == typeof(Plugin).Assembly.GetName().Name) return typeof(Plugin).Assembly;
        if (name.Name is not null && shared.TryGetValue(name.Name, out var contract))
        {
            if (!StringComparer.OrdinalIgnoreCase.Equals(name.FullName, contract.GetName().FullName)) throw new FileLoadException("Shared contract identity mismatch");
            return contract;
        }
        var path = resolver.ResolveAssemblyToPath(name);
        if (path is null && name.Name is not null && PluginManager.IsDllName(name.Name + ".dll"))
        {
            foreach (var root in new[] { directory }.Concat(dependencies))
            {
                var candidate = Path.GetFullPath(Path.Combine(root, name.Name + ".dll"));
                if (!File.Exists(candidate)) continue;
                var actual = AssemblyName.GetAssemblyName(candidate);
                if (name.Version is null
                    ? AssemblyName.ReferenceMatchesDefinition(name, actual)
                    : StringComparer.OrdinalIgnoreCase.Equals(name.FullName, actual.FullName))
                {
                    path = candidate;
                    break;
                }
            }
        }
        return path is null ? null : LoadFromAssemblyPath(path);
    }
    protected override IntPtr LoadUnmanagedDll(string name)
    {
        var path = resolver.ResolveUnmanagedDllToPath(name);
        return path is null ? IntPtr.Zero : LoadUnmanagedDllFromPath(path);
    }
}
