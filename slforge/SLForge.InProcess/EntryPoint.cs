using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace SLForge.InProcess;

[StructLayout(LayoutKind.Sequential)]
public struct ProbeResult
{
    public int Size;
    public int ProcessId;
    public long NativeValue;
}

[StructLayout(LayoutKind.Sequential)]
public struct BenchmarkResult
{
    public int Size;
    public int Iterations;
    public long ElapsedTicks;
    public long Frequency;
    public long AllocatedBytes;
    public long LastValue;
}

[StructLayout(LayoutKind.Sequential)]
public struct DamageProbe
{
    public int Size;
    public int Victim;
    public float Damage;
    public int Cancelled;
}

[StructLayout(LayoutKind.Sequential)]
public struct NativeDamage
{
    public int Victim;
    public int Attacker;
    public int HasAttacker;
    public int Cancelled;
    public double Damage;
}

[StructLayout(LayoutKind.Sequential)]
public struct NativeConnectionOpening
{
    public int ConnectionId;
    public int Cancelled;
}

[StructLayout(LayoutKind.Sequential)]
public unsafe struct ManagedServiceCallArgs
{
    public byte* ServicePtr;
    public int ServiceLen;
    public uint Version;
    public byte* MethodPtr;
    public int MethodLen;
    public byte* ArgsPtr;
    public int ArgsLen;
    public byte* OutPtr;
    public int OutLen;
    public int* OutWritten;
}

public static unsafe class EntryPoint
{
    static PluginManager? manager;
    static readonly System.Text.UTF8Encoding StrictUtf8 = new(false, true);

    static string Text(byte* text, int length)
    {
        if (text == null || length <= 0 || length > 32768) throw new ArgumentException("Invalid UTF-8 input");
        return StrictUtf8.GetString(new ReadOnlySpan<byte>(text, length));
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int StartHost()
    {
        try { if (manager is not null) return 1; manager = new PluginManager(); return 0; }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int SetServiceDispatch(IntPtr call, IntPtr drain, IntPtr context)
    {
        try
        {
            SLForge.SDK.SlForgeNative.Configure(call, drain, context);
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int SetGameApi(IntPtr api)
    {
        try
        {
            if (api == IntPtr.Zero) return 1;
            SLForge.SDK.SlForgeGame.SetApi(*(SLForge.SDK.GameApiNative*)api);
            return 0;
        }
        catch (Exception) { return 2; }
    }

    /// Optional additive export for per-plugin cost attribution. ABI version stays 2.
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static unsafe int SetCallCostSink(IntPtr context, delegate* unmanaged[Cdecl]<IntPtr, byte*, int, byte*, int, ulong, void> sink)
    {
        try
        {
            var host = manager ?? throw new InvalidOperationException("Host is not started");
            if (context == IntPtr.Zero || sink == null) host.ClearCostSink();
            else host.SetCostSink(context, sink);
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int HostCommand(int command, byte* text, int length)
    {
        try
        {
            var host = manager ?? throw new InvalidOperationException("Host is not started");
            var arg = Text(text, length);
            if (command == 4) Console.Error.WriteLine("SLForge plugins: " + string.Join(", ", host.Ids));
            else if (command == 1) host.Load(arg);
            else if (command == 2) host.Unload(arg);
            else if (command == 3) host.Reload(arg);
            else if (command == 5) host.LoadScopes(arg);
            else return 1;
            return 0;
        }
        catch (Exception error) { try { Console.Error.WriteLine($"SLForge lifecycle: {error}"); } catch { } return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int HostPlayer(int kind, int connection, uint netId, int playerId)
    {
        try { (manager ?? throw new InvalidOperationException("Host is not started")).Player(kind, connection, netId, playerId); return 0; }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int HostConnection(int kind, int connectionId)
    {
        try { (manager ?? throw new InvalidOperationException("Host is not started")).Connection(kind, connectionId); return 0; }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int HostConnectionOpening(NativeConnectionOpening* value)
    {
        try
        {
            if (value == null || value->Cancelled is < 0 or > 1) return 1;
            var result = *value;
            (manager ?? throw new InvalidOperationException("Host is not started")).ConnectionOpening(ref result);
            *value = result;
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int HostDamage(NativeDamage* damage)
    {
        try
        {
            if (damage == null || damage->HasAttacker is < 0 or > 1 || damage->Cancelled is < 0 or > 1) return 1;
            var result = *damage;
            (manager ?? throw new InvalidOperationException("Host is not started")).Damage(ref result);
            *damage = result;
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int ManagedServiceCall(ManagedServiceCallArgs* args)
    {
        try
        {
            if (args == null || args->OutWritten == null) return 2;
            *args->OutWritten = 0;
            var host = manager;
            if (host is null) return WriteAbiError(args->OutPtr, args->OutLen, args->OutWritten, "unavailable", "Host is not started");
            var service = Text(args->ServicePtr, args->ServiceLen);
            var method = Text(args->MethodPtr, args->MethodLen);
            var payload = args->ArgsPtr == null || args->ArgsLen <= 0
                ? ReadOnlySpan<byte>.Empty
                : new ReadOnlySpan<byte>(args->ArgsPtr, args->ArgsLen);
            var result = host.CallAbiService(service, version: args->Version, method, payload);
            return WriteOut(args->OutPtr, args->OutLen, args->OutWritten, result, 0);
        }
        catch (KeyNotFoundException error)
        {
            return args == null || args->OutWritten == null
                ? 2
                : WriteAbiError(args->OutPtr, args->OutLen, args->OutWritten, "not_found", error.Message);
        }
        catch (SLForge.SDK.ServiceCallException error)
        {
            return args == null || args->OutWritten == null
                ? 2
                : WriteAbiError(args->OutPtr, args->OutLen, args->OutWritten, error.Code, error.Message);
        }
        catch (Exception error)
        {
            return args == null || args->OutWritten == null
                ? 2
                : WriteAbiError(args->OutPtr, args->OutLen, args->OutWritten, "internal", error.Message);
        }
    }

    static int WriteAbiError(byte* outPtr, int outLen, int* outWritten, string code, string message)
    {
        var w = new SLForge.SDK.AbiWriter();
        w.String(code);
        w.String(message);
        return WriteOut(outPtr, outLen, outWritten, w.ToArray(), 1);
    }

    static int WriteOut(byte* outPtr, int outLen, int* outWritten, byte[] bytes, int status)
    {
        if (bytes.Length > outLen || outPtr == null)
        {
            *outWritten = bytes.Length;
            return 3;
        }
        bytes.AsSpan().CopyTo(new Span<byte>(outPtr, bytes.Length));
        *outWritten = bytes.Length;
        return status;
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int StopHost()
    {
        try
        {
            var host = manager;
            if (host is null) return 1;
            host.ClearCostSink();
            host.Dispose();
            manager = null;
            SLForge.SDK.SlForgeNative.Reset();
            SLForge.SDK.SlForgeGame.Reset();
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int AbiVersion() => 2;

    // This fixture only touches a borrowed event and a separate native counter.
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int Damage(DamageProbe* incoming, delegate* unmanaged[Cdecl]<long, long*, int> add)
    {
        try
        {
            if (incoming == null || incoming->Size != sizeof(DamageProbe) || add == null) return 1;
            var value = *incoming;
            if (value.Victim == -1) throw new InvalidOperationException("Fixture exception");
            long ignored = 0;
            if (add(1, &ignored) != 0) return 3;
            value.Damage *= 0.5f;
            if (value.Victim == 42) value.Cancelled = 1;
            *incoming = value;
            return 0;
        }
        catch (Exception) { return 2; }
    }

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static long Identity(long value) => value;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static long ManagedIdentity(long value) => value;

    // Measures calls inside a single managed invocation; mode 0 is managed-to-managed,
    // mode 1 invokes the supplied native callback on each iteration.
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int Benchmark(int mode, int iterations, delegate* unmanaged[Cdecl]<long, long*, int> add, BenchmarkResult* result)
    {
        try
        {
            if (result == null || result->Size != sizeof(BenchmarkResult) || iterations <= 0 || (mode != 0 && mode != 1) || (mode == 1 && add == null)) return 1;
            long value = 0;
            var allocated = GC.GetAllocatedBytesForCurrentThread();
            var start = System.Diagnostics.Stopwatch.GetTimestamp();
            for (var i = 0; i < iterations; i++)
            {
                if (mode == 0) value = ManagedIdentity(i);
                else if (add(0, &value) != 0) return 3;
            }
            result->ElapsedTicks = System.Diagnostics.Stopwatch.GetTimestamp() - start;
            result->AllocatedBytes = GC.GetAllocatedBytesForCurrentThread() - allocated;
            result->Frequency = System.Diagnostics.Stopwatch.Frequency;
            result->Iterations = iterations;
            result->LastValue = value;
            return 0;
        }
        catch (Exception) { return 2; }
    }

    // All data is borrowed only for this synchronous call. Exceptions never cross the ABI.
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static int Probe(delegate* unmanaged[Cdecl]<long, long*, int> add, long amount, ProbeResult* result)
    {
        try
        {
            if (add == null || result == null || result->Size != sizeof(ProbeResult)) return 1;
            long value = 0;
            var status = add(amount, &value);
            if (status != 0) return status;
            result->ProcessId = Environment.ProcessId;
            result->NativeValue = value;
            return 0;
        }
        catch (Exception)
        {
            return 2;
        }
    }
}
