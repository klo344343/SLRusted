using System.Runtime.InteropServices;

namespace SLForge.InProcess;

public static class EntryPoint
{
    // Omit dispatch exports so the test proves the version check runs before lookup.
    [UnmanagedCallersOnly]
    public static int AbiVersion() => 1;
}
