using System.Runtime.InteropServices;

namespace SLForge.SDK;

[StructLayout(LayoutKind.Sequential)]
public readonly struct EntityHandle(uint id, uint generation) : IEquatable<EntityHandle>
{
    public uint Id { get; } = id;
    public uint Generation { get; } = generation;
    public bool Equals(EntityHandle other) => Id == other.Id && Generation == other.Generation;
    public override bool Equals(object? obj) => obj is EntityHandle other && Equals(other);
    public override int GetHashCode() => HashCode.Combine(Id, Generation);
    public override string ToString() => $"{Id}:{Generation}";
}

[StructLayout(LayoutKind.Sequential)]
internal struct PlayerInfoNative
{
    public int ConnectionId;
    public uint NetId;
    public int PlayerId;
    public int Exists;
}

[StructLayout(LayoutKind.Sequential)]
internal unsafe struct GameApiNative
{
    public IntPtr Ctx;
    public delegate* unmanaged[Cdecl]<IntPtr, EntityHandle, PlayerInfoNative*, int> PlayerInfo;
    public delegate* unmanaged[Cdecl]<IntPtr, EntityHandle, float*, int> PlayerGetHealth;
    public delegate* unmanaged[Cdecl]<IntPtr, EntityHandle, float, int> PlayerSetHealth;
    public delegate* unmanaged[Cdecl]<IntPtr, EntityHandle, int*, int> ObjectExists;
    public delegate* unmanaged[Cdecl]<IntPtr, int, EntityHandle*, int> PlayerHandle;
    public delegate* unmanaged[Cdecl]<IntPtr, uint, EntityHandle*, int> ObjectHandle;
}

public static unsafe class SlForgeGame
{
    internal static GameApiNative Api;
    internal static int ApiReady;
    static int ownerThread;

    internal static void SetApi(GameApiNative api)
    {
        Api = api;
        ApiReady = 1;
        System.Threading.Volatile.Write(ref ownerThread, Environment.CurrentManagedThreadId);
    }
    internal static void Reset()
    {
        System.Threading.Volatile.Write(ref ownerThread, 0);
        ApiReady = 0;
        Api = default;
    }

    static void Ensure()
    {
        if (System.Threading.Volatile.Read(ref ownerThread) != Environment.CurrentManagedThreadId)
            throw new InvalidOperationException("Game API requires the host owner thread");
        if (ApiReady == 0) throw new InvalidOperationException("Game API is not available");
    }

    static void Check(int status)
    {
        if (status == 0) return;
        throw status switch
        {
            1 => new InvalidOperationException("Game state is not available in this callback"),
            2 => new KeyNotFoundException("Entity handle is stale or invalid"),
            3 => new ArgumentException("Invalid game API argument"),
            _ => new InvalidOperationException($"Game API call failed: {status}")
        };
    }

    public static bool TryGetPlayer(EntityHandle handle, out Player player)
    {
        Ensure();
        var info = default(PlayerInfoNative);
        var status = Api.PlayerInfo(Api.Ctx, handle, &info);
        if (status == 2) { player = default; return false; }
        Check(status);
        player = new Player(handle, info.ConnectionId, info.NetId, info.PlayerId);
        return info.Exists != 0;
    }

    public static bool TryGetPlayer(int connectionId, out Player player)
    {
        Ensure();
        var handle = default(EntityHandle);
        var status = Api.PlayerHandle(Api.Ctx, connectionId, &handle);
        if (status == 2) { player = default; return false; }
        Check(status);
        return TryGetPlayer(handle, out player);
    }

    public static bool TryGetObject(uint netId, out GameObject obj)
    {
        Ensure();
        var handle = default(EntityHandle);
        var status = Api.ObjectHandle(Api.Ctx, netId, &handle);
        if (status == 2) { obj = default; return false; }
        Check(status);
        obj = new GameObject(handle);
        return obj.Exists;
    }

    public static float GetPlayerHealth(EntityHandle handle)
    {
        Ensure();
        float value = 0;
        Check(Api.PlayerGetHealth(Api.Ctx, handle, &value));
        return value;
    }

    public static void SetPlayerHealth(EntityHandle handle, float value)
    {
        Ensure();
        Check(Api.PlayerSetHealth(Api.Ctx, handle, value));
    }

    public static bool ObjectExists(EntityHandle handle)
    {
        Ensure();
        int exists = 0;
        var status = Api.ObjectExists(Api.Ctx, handle, &exists);
        if (status == 2) return false;
        Check(status);
        return exists != 0;
    }
}

public readonly struct Player(EntityHandle handle, int connectionId, uint netId, int playerId)
{
    public EntityHandle Handle { get; } = handle;
    public int ConnectionId { get; } = connectionId;
    public uint NetId { get; } = netId;
    public int PlayerId { get; } = playerId;
    public float Health => SlForgeGame.GetPlayerHealth(Handle);
    public void SetHealth(float value) => SlForgeGame.SetPlayerHealth(Handle, value);
}

public readonly struct GameObject(EntityHandle handle)
{
    public EntityHandle Handle { get; } = handle;
    public bool Exists => SlForgeGame.ObjectExists(Handle);
}
