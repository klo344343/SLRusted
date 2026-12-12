using System.Buffers;
using System.Buffers.Binary;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

[assembly: InternalsVisibleTo("SLForge.InProcess")]

namespace SLForge.SDK;

public interface IModuleContext
{
    IServiceAccess Services { get; }
}

public interface IServiceAccess
{
    T Get<T>() where T : class;
    void Register<T>(T service) where T : class;
}

/// <summary>ABI-callable service exposed by a managed module to Rust/other language callers.</summary>
public interface ISlForgeAbiService
{
    string ServiceId { get; }
    uint Version { get; }
    byte[] Call(string method, ReadOnlySpan<byte> args);
}

public sealed class ServiceCallException : Exception
{
    public string Code { get; }
    public ServiceCallException(string code, string message) : base(message) => Code = code;
}

[AttributeUsage(AttributeTargets.Class)]
public sealed class SlForgeServiceAttribute : Attribute { }

/// <summary>Direct in-process native service dispatch. Set by the host before plugins load.</summary>
public static unsafe class SlForgeNative
{
    internal static delegate* unmanaged[Cdecl]<IntPtr, ulong, byte*, int, uint, byte*, int, byte*, int, byte*, int, int*, int> Call;
    internal static delegate* unmanaged[Cdecl]<IntPtr, ulong, byte*, int, int*, int> Drain;
    internal static IntPtr CallContext;
    static int ownerThread;
    internal static void Configure(IntPtr call, IntPtr drain, IntPtr context)
    {
        Call = (delegate* unmanaged[Cdecl]<IntPtr, ulong, byte*, int, uint, byte*, int, byte*, int, byte*, int, int*, int>)call;
        Drain = (delegate* unmanaged[Cdecl]<IntPtr, ulong, byte*, int, int*, int>)drain;
        CallContext = context;
        System.Threading.Volatile.Write(ref ownerThread, Environment.CurrentManagedThreadId);
    }
    static void EnsureOwner()
    {
        if (System.Threading.Volatile.Read(ref ownerThread) != Environment.CurrentManagedThreadId)
            throw new InvalidOperationException("Native service dispatch requires the host owner thread");
    }
    static long nextRequestId;
    static ulong NextRequestId()
    {
        var id = unchecked((ulong)System.Threading.Interlocked.Increment(ref nextRequestId));
        return id != 0 ? id : throw new InvalidOperationException("Native request IDs exhausted");
    }
    static readonly object EventGate = new();
    static readonly List<(string Service, uint Version, string Name, Action<byte[]> Handler)> EventHandlers = new();

    public static byte[] Invoke(string service, uint version, string method, byte[] args)
    {
        EnsureOwner();
        var call = Call;
        if (call == null) throw new InvalidOperationException("Native service dispatch is not available");
        var serviceBytes = System.Text.Encoding.UTF8.GetBytes(service);
        var methodBytes = System.Text.Encoding.UTF8.GetBytes(method);
        var requestId = NextRequestId();
        var output = new byte[4096];
        byte[] result;
        fixed (byte* s = serviceBytes, m = methodBytes, a = args, o = output)
        {
            var written = 0;
            var status = call(CallContext, requestId, s, serviceBytes.Length, version, m, methodBytes.Length, a, args.Length, o, output.Length, &written);
            if (status == 0)
            {
                if (written < 0 || written > output.Length) throw new InvalidOperationException("Invalid native service response");
                result = output.AsSpan(0, written).ToArray();
            }
            else if (status == 1 && written >= 0 && written <= output.Length)
            {
                var error = ParseError(output.AsSpan(0, written));
                throw new ServiceCallException(error.Code, error.Message);
            }
            else if (status == 3)
            {
                if (written <= 0 || written > 1024 * 1024) throw new InvalidOperationException("Invalid native service buffer size");
                output = new byte[written];
                fixed (byte* o2 = output)
                {
                    written = 0;
                    status = call(CallContext, requestId, s, serviceBytes.Length, version, m, methodBytes.Length, a, args.Length, o2, output.Length, &written);
                    if (status == 0 && written >= 0 && written <= output.Length) result = output.AsSpan(0, written).ToArray();
                    else if (status == 1 && written >= 0 && written <= output.Length)
                    {
                        var error = ParseError(output.AsSpan(0, written));
                        throw new ServiceCallException(error.Code, error.Message);
                    }
                    else throw new ServiceCallException("native_error", $"Native service call failed: {status}");
                }
            }
            else throw new ServiceCallException("native_error", $"Native service call failed: {status}");
        }
        DrainEvents();
        return result;
    }

    public static IDisposable Subscribe(string service, uint version, string name, Action<byte[]> handler)
    {
        ArgumentNullException.ThrowIfNull(handler);
        lock (EventGate) EventHandlers.Add((service, version, name, handler));
        return new Subscription(service, version, name, handler);
    }

    public static void DrainEvents()
    {
        EnsureOwner();
        var drain = Drain;
        if (drain == null) return;
        var buffer = new byte[4096];
        var requestId = NextRequestId();
        int written = 0;
        int status;
        fixed (byte* b = buffer) status = drain(CallContext, requestId, b, buffer.Length, &written);
        if (status == 3)
        {
            if (written <= 0 || written > 1024 * 1024) return;
            buffer = new byte[written];
            fixed (byte* b = buffer) status = drain(CallContext, requestId, b, buffer.Length, &written);
        }
        if (status != 0 || written <= 0 || written > buffer.Length) return;
        DispatchEvents(buffer.AsSpan(0, written));
    }

    static void DispatchEvents(ReadOnlySpan<byte> bytes)
    {
        try
        {
            var reader = new AbiReader(bytes);
            var count = reader.UInt32();
            for (uint i = 0; i < count; i++)
            {
                var service = reader.String();
                var version = reader.UInt32();
                var name = reader.String();
                var len = checked((int)reader.UInt32());
                var payload = reader.TakeBytes(len).ToArray();
                (string Service, uint Version, string Name, Action<byte[]> Handler)[] handlers;
                lock (EventGate) handlers = EventHandlers.Where(h => h.Service == service && h.Version == version && h.Name == name).ToArray();
                foreach (var handler in handlers)
                {
                    try { handler.Handler(payload); }
                    catch (Exception error) { Console.Error.WriteLine($"SLForge service event: {error}"); }
                }
            }
            reader.Finish();
        }
        catch (Exception error) { Console.Error.WriteLine($"SLForge event drain: {error}"); }
    }

    static (string Code, string Message) ParseError(ReadOnlySpan<byte> bytes)
    {
        try
        {
            var reader = new AbiReader(bytes);
            var code = reader.String();
            var message = reader.String();
            reader.Finish();
            return (code, message);
        }
        catch
        {
            return ("native_error", "Invalid native service error");
        }
    }

    internal static void Reset()
    {
        System.Threading.Volatile.Write(ref ownerThread, 0);
        Call = null;
        Drain = null;
        CallContext = IntPtr.Zero;
        lock (EventGate) EventHandlers.Clear();
    }

    sealed class Subscription(string service, uint version, string name, Action<byte[]> handler) : IDisposable
    {
        public void Dispose() { lock (EventGate) EventHandlers.RemoveAll(h => ReferenceEquals(h.Handler, handler) && h.Service == service && h.Version == version && h.Name == name); }
    }
}

public ref struct AbiReader(ReadOnlySpan<byte> bytes)
{
    ReadOnlySpan<byte> bytes = bytes;
    int pos = 0;

    public int Remaining => bytes.Length - pos;
    public void Finish() { if (pos != bytes.Length) throw new InvalidDataException("Trailing ABI bytes"); }
    ReadOnlySpan<byte> Take(int len)
    {
        if (len < 0 || pos > bytes.Length - len) throw new InvalidDataException("Unexpected end of ABI");
        var slice = bytes.Slice(pos, len);
        pos += len;
        return slice;
    }
    public ReadOnlySpan<byte> TakeBytes(int len) => Take(len);
    public bool Bool() => Take(1)[0] switch { 0 => false, 1 => true, _ => throw new InvalidDataException("Invalid bool") };
    public int Int32() => BinaryPrimitives.ReadInt32LittleEndian(Take(4));
    public uint UInt32() => BinaryPrimitives.ReadUInt32LittleEndian(Take(4));
    public long Int64() => BinaryPrimitives.ReadInt64LittleEndian(Take(8));
    public float Single() => BinaryPrimitives.ReadSingleLittleEndian(Take(4));
    public double Double() => BinaryPrimitives.ReadDoubleLittleEndian(Take(8));
    public string String()
    {
        var len = checked((int)UInt32());
        return System.Text.Encoding.UTF8.GetString(Take(len));
    }
}

public sealed class AbiWriter
{
    readonly System.Buffers.ArrayBufferWriter<byte> buffer = new(256);
    public void Bool(bool value) => WriteByte((byte)(value ? 1 : 0));
    public void Int32(int value) { Span<byte> b = stackalloc byte[4]; BinaryPrimitives.WriteInt32LittleEndian(b, value); buffer.Write(b); }
    public void UInt32(uint value) { Span<byte> b = stackalloc byte[4]; BinaryPrimitives.WriteUInt32LittleEndian(b, value); buffer.Write(b); }
    public void Int64(long value) { Span<byte> b = stackalloc byte[8]; BinaryPrimitives.WriteInt64LittleEndian(b, value); buffer.Write(b); }
    public void Single(float value) { Span<byte> b = stackalloc byte[4]; BinaryPrimitives.WriteSingleLittleEndian(b, value); buffer.Write(b); }
    public void Double(double value) { Span<byte> b = stackalloc byte[8]; BinaryPrimitives.WriteDoubleLittleEndian(b, value); buffer.Write(b); }
    public void String(string value)
    {
        ArgumentNullException.ThrowIfNull(value);
        var bytes = System.Text.Encoding.UTF8.GetBytes(value);
        UInt32(checked((uint)bytes.Length));
        buffer.Write(bytes);
    }
    public byte[] ToArray() => buffer.WrittenSpan.ToArray();
    void WriteByte(byte value) { Span<byte> b = [value]; buffer.Write(b); }
}
