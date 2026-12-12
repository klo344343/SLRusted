using System.Text.Json;

namespace SLForge.SDK;

/// <summary>A managed plugin instance. The host calls lifecycle methods serially.</summary>
public abstract class Plugin
{
    /// <summary>Scoped services and remote calls, available after the host loads the plugin.</summary>
    public IModuleContext Context { get; internal set; } = null!;
    /// <summary>The scoped configuration folder when loaded from a server installation.</summary>
    public string? ConfigurationDirectory { get; internal set; }
    /// <summary>The scoped data folder when loaded from a server installation.</summary>
    public string? DataDirectory { get; internal set; }

    /// <summary>Reads settings.json, writing the supplied defaults only on first use.</summary>
    protected T LoadOrCreateConfig<T>(T defaults) where T : class
    {
        var directory = ConfigurationDirectory
            ?? throw new InvalidOperationException("This host did not provide a configuration directory");
        var file = Path.Combine(directory, "settings.json");
        if (!File.Exists(file))
        {
            Directory.CreateDirectory(directory);
            var temporary = Path.Combine(directory, $".settings-{Guid.NewGuid():N}.tmp");
            try
            {
                using (var stream = new FileStream(temporary, FileMode.CreateNew))
                    JsonSerializer.Serialize(stream, defaults, new JsonSerializerOptions { WriteIndented = true });
                try { File.Move(temporary, file); }
                catch (IOException) when (File.Exists(file)) { }
            }
            finally { File.Delete(temporary); }
        }
        return JsonSerializer.Deserialize<T>(File.ReadAllText(file))
            ?? throw new InvalidDataException($"Invalid plugin settings: {file}");
    }

    public abstract void OnEnabled();
    public abstract void OnDisabled();

    /// <summary>A Mirror connection is about to be registered. Cancelling rejects it.</summary>
    public virtual void OnConnectionOpening(ConnectionOpeningEvent connection) { }
    /// <summary>A Mirror connection was registered.</summary>
    public virtual void OnConnectionOpened(ConnectionEvent connection) { }
    /// <summary>A previously registered Mirror connection was removed.</summary>
    public virtual void OnConnectionClosed(ConnectionEvent connection) { }
    /// <summary>A player was added, possibly before authentication. IDs are not durable handles.</summary>
    public virtual void OnPlayerAdded(PlayerEvent player) { }
    /// <summary>Called after authentication online, or player creation in offline mode.</summary>
    public virtual void OnPlayerJoined(PlayerEvent player) { }
    /// <summary>A previously added real player is about to be removed.</summary>
    public virtual void OnPlayerLeaving(PlayerEvent player) { }
    /// <summary>Runs synchronously before the Rust damage pipeline commits.</summary>
    public virtual void OnBeforeDamage(BeforeDamageEvent damage) { }
}

/// <summary>A C# module registers services that other managed plugins can consume.</summary>
public abstract class SLForgeModule : Plugin
{
    public sealed override void OnEnabled() => OnRegister(Context);
    public sealed override void OnDisabled() => OnUnregister();
    public abstract void OnRegister(IModuleContext context);
    public virtual void OnUnregister() { }
}

public sealed record ConnectionEvent(int ConnectionId);

public sealed class ConnectionOpeningEvent
{
    public int ConnectionId { get; }
    public bool IsCancelled { get; private set; }
    public ConnectionOpeningEvent(int connectionId, bool cancelled = false)
    {
        ConnectionId = connectionId;
        IsCancelled = cancelled;
    }
    public void Cancel() => IsCancelled = true;
}

public sealed record PlayerEvent(int ConnectionId, uint NetId, int PlayerId);

public sealed class BeforeDamageEvent
{
    public const double MaxDamage = 1_000_000;
    public int Victim { get; }
    public int? Attacker { get; }
    public double Damage { get; private set; }
    public bool IsCancelled { get; private set; }

    public BeforeDamageEvent(int victim, int? attacker, double damage, bool cancelled = false)
    {
        Victim = victim;
        Attacker = attacker;
        Damage = damage;
        IsCancelled = cancelled;
    }

    public void SetDamage(double damage)
    {
        if (!double.IsFinite(damage) || damage < 0 || damage > MaxDamage)
            throw new ArgumentOutOfRangeException(nameof(damage));
        Damage = damage;
    }

    public void Cancel() => IsCancelled = true;
}
