using SLForge.SDK;
using System.Linq;

public sealed class Fixture : Plugin
{
    public override void OnEnabled()
    {
        Write("enabled");
        if (ConfigurationDirectory is not null && DataDirectory is not null)
        {
            var settings = LoadOrCreateConfig(new Settings { Value = "default" });
            Write($"scoped:{System.IO.Path.GetFileName(ConfigurationDirectory)}:{settings.Value}");
        }
        if (System.Environment.GetEnvironmentVariable("SLFORGE_TEST_SERVICE") == "1")
        {
            var args = new AbiWriter();
            args.Int64(1);
            var bytes = SlForgeNative.Invoke("slforge.example.counter", 1, "increment", args.ToArray());
            var reader = new AbiReader(bytes);
            Write("service-increment:" + reader.Int64());
        }
        if (System.Environment.GetEnvironmentVariable("SLFORGE_TEST_THREAD") == "1")
        {
            var thread = new System.Threading.Thread(() =>
            {
                try { SlForgeNative.DrainEvents(); Write("service-thread-fail"); }
                catch (System.InvalidOperationException) { Write("service-thread-rejected"); }
                try { SlForgeGame.TryGetPlayer(1, out _); Write("game-thread-fail"); }
                catch (System.InvalidOperationException) { Write("game-thread-rejected"); }
            });
            thread.Start();
            thread.Join();
        }
        CheckHandlesDuringCommand();
    }
    public sealed class Settings
    {
        public string Value { get; set; } = "";
    }
    public override void OnDisabled() => Write("disabled");
    static void CheckHandlesDuringCommand()
    {
        var dir = System.Environment.GetEnvironmentVariable("SLFORGE_TEST_HANDLES_DIR");
        if (dir is null) return;
        var currentPath = System.IO.Path.Combine(dir, "current.txt");
        var savedPath = System.IO.Path.Combine(dir, "handles.txt");
        if (!System.IO.File.Exists(currentPath)) return;
        var current = System.IO.File.ReadAllText(currentPath).Split(',');
        if (System.IO.File.Exists(savedPath))
        {
            var old = System.IO.File.ReadAllText(savedPath).Split(',').Select(value => uint.Parse(value)).ToArray();
            if (old[0] != uint.Parse(current[0]) || old[2] != uint.Parse(current[1]))
            {
                Write(SlForgeGame.TryGetPlayer(new EntityHandle(old[0], old[1]), out _) ? "stale-player-fail" : "stale-player-ok");
                Write(SlForgeGame.ObjectExists(new EntityHandle(old[2], old[3])) ? "stale-object-fail" : "stale-object-ok");
            }
        }
        if (!SlForgeGame.TryGetPlayer(int.Parse(current[0]), out var player) ||
            !SlForgeGame.TryGetObject(uint.Parse(current[1]), out var obj))
            throw new System.InvalidOperationException("Could not resolve current handles");
        System.IO.File.WriteAllText(savedPath, $"{player.Handle.Id},{player.Handle.Generation},{obj.Handle.Id},{obj.Handle.Generation}");
        Write("handles-captured");
    }
    public override void OnPlayerAdded(PlayerEvent player)
    {
        Write("added:" + player.ConnectionId);
        if (System.Environment.GetEnvironmentVariable("SLFORGE_TEST_EVENT_GAME_API") == "1")
        {
            try
            {
                SlForgeGame.TryGetPlayer(player.ConnectionId, out _);
                Write("event-game-api-fail");
            }
            catch (System.InvalidOperationException) { Write("event-game-api-unavailable"); }
        }
        var dir = System.Environment.GetEnvironmentVariable("SLFORGE_TEST_HANDLES_DIR");
        if (dir is not null)
            System.IO.File.WriteAllText(System.IO.Path.Combine(dir, "current.txt"), $"{player.ConnectionId},{player.NetId}");
    }
    public override void OnPlayerJoined(PlayerEvent player) => Write("joined:" + player.ConnectionId);
    public override void OnPlayerLeaving(PlayerEvent player)
    {
        Write("leaving:" + player.ConnectionId);
    }
    public override void OnBeforeDamage(BeforeDamageEvent damage)
    {
        Write("damage:" + damage.Damage);
        if (damage.Damage == 10) damage.SetDamage(5);
        if (damage.Damage == 20) damage.Cancel();
        if (damage.Damage == 30) System.Threading.Thread.Sleep(1500);
        if (damage.Damage == 40) damage.SetDamage(double.NaN);
    }

    static void Write(string text)
    {
        var path = System.Environment.GetEnvironmentVariable("SLFORGE_TEST_LOG");
        if (path is not null) System.IO.File.AppendAllText(path, text + "\n");
    }
}

public sealed class FailingFixture : Plugin
{
    public override void OnEnabled() => throw new System.InvalidOperationException("enable failed");
    public override void OnDisabled() { }
}

/// Writes an invalid value through reflection to bypass the SDK setter. The host must discard
/// only this plugin's mutation and keep mutations made by earlier plugins in the same event.
public sealed class CorruptFixture : Plugin
{
    public override void OnEnabled() { }
    public override void OnDisabled() { }
    public override void OnBeforeDamage(BeforeDamageEvent damage)
    {
        typeof(BeforeDamageEvent).GetProperty(nameof(BeforeDamageEvent.Damage))!
            .GetSetMethod(nonPublic: true)!
            .Invoke(damage, new object[] { double.NaN });
    }
}
