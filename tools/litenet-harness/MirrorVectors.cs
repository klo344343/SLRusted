using System.Reflection;

// Reference encodings from the game's Mirror.dll for crates/mirror-proto.

static class MirrorVectors
{
    // Extension methods are invoked by exact signature: overload resolution would need the game's
    // span types.
    static readonly Type Ext = typeof(Mirror.NetworkWriterExtensions);

    static void Call(Mirror.NetworkWriter w, string name, Type t, object? value) =>
        Ext.GetMethod(name, new[] { typeof(Mirror.NetworkWriter), t })!.Invoke(null, new[] { w, value });

    static string Hex(Mirror.NetworkWriter w) => Convert.ToHexString(w.ToArray());

    public static int Write(string path)
    {
        // Registers Writer<T> for the built-in types and messages, like the RuntimeInitializeOnLoad hook.
        typeof(Mirror.NetworkWriter).Assembly.GetType("Mirror.GeneratedNetworkCode")!.GetMethod("InitReadWriters")!.Invoke(null, null);

        var varuints = new ulong[] { 0, 240, 241, 2287, 2288, 67823, 67824, 16777215, 16777216, 0xFFFFFFFF, 0x100000000,
            0xFFFFFFFFFF, 0x10000000000, 0xFFFFFFFFFFFF, 0x1000000000000, 0xFFFFFFFFFFFFFF, ulong.MaxValue };
        var varuintHex = varuints.Select(v =>
        {
            var w = new Mirror.NetworkWriter();
            Mirror.Compression.CompressVarUInt(w, v);
            return Hex(w);
        }).ToList();
        var varints = new long[] { 0, -1, 1, -64, 64, long.MinValue, long.MaxValue };
        var varintHex = varints.Select(v =>
        {
            var w = new Mirror.NetworkWriter();
            Mirror.Compression.CompressVarInt(w, v);
            return Hex(w);
        }).ToList();

        var mixed = new Mirror.NetworkWriter();
        Call(mixed, "WriteString", typeof(string), null);
        Call(mixed, "WriteString", typeof(string), "");
        Call(mixed, "WriteString", typeof(string), "zażółć 🙂");
        Call(mixed, "WriteBytesAndSize", typeof(byte[]), null);
        Call(mixed, "WriteBytesAndSize", typeof(byte[]), new byte[0]);
        Call(mixed, "WriteBytesAndSize", typeof(byte[]), new byte[] { 1, 2, 3 });
        Ext.GetMethod("WriteArray")!.MakeGenericMethod(typeof(int)).Invoke(null, new object?[] { mixed, new[] { 7, -8 } });
        Ext.GetMethod("WriteArray")!.MakeGenericMethod(typeof(int)).Invoke(null, new object?[] { mixed, null });
        Call(mixed, "WriteIntNullable", typeof(int?), null);
        Call(mixed, "WriteIntNullable", typeof(int?), 42);
        Call(mixed, "WriteVector3", typeof(UnityEngine.Vector3), new UnityEngine.Vector3(1.5f, -2f, 3.25f));
        Call(mixed, "WriteQuaternion", typeof(UnityEngine.Quaternion), new UnityEngine.Quaternion(0.1f, 0.2f, 0.3f, 0.9f));
        Call(mixed, "WriteColor32", typeof(UnityEngine.Color32), new UnityEngine.Color32(1, 2, 3, 4));
        Call(mixed, "WriteDouble", typeof(double), 1234.5678);
        Call(mixed, "WriteBool", typeof(bool), true);
        Call(mixed, "WriteULong", typeof(ulong), 0x0102030405060708UL);

        var batcher = new Mirror.Batcher(30);
        for (byte i = 0; i < 5; i++)
        {
            var message = Enumerable.Repeat(i, 10).ToArray();
            batcher.AddMessage(new ArraySegment<byte>(message), 1.5);
        }
        var batches = new List<string>();
        while (true)
        {
            var w = new Mirror.NetworkWriter();
            if (!batcher.GetBatch(w)) break;
            batches.Add(Hex(w));
        }

        var ping = new Mirror.NetworkWriter();
        typeof(Mirror.NetworkMessages).GetMethod("Pack")!.MakeGenericMethod(typeof(Mirror.NetworkPingMessage))
            .Invoke(null, new object[] { new Mirror.NetworkPingMessage(98.25), ping });

        // PrimitiveObjectToy (AdminToyBase + own SyncVars) created without Unity: the delta path of
        // NetworkBehaviour.Serialize touches no native code.
        var toyType = typeof(AdminToys.PrimitiveObjectToy);
        var toy = (AdminToys.PrimitiveObjectToy)System.Runtime.CompilerServices.RuntimeHelpers.GetUninitializedObject(toyType);
        typeof(Mirror.NetworkBehaviour).GetField("syncObjects", BindingFlags.NonPublic | BindingFlags.Instance)!
            .SetValue(toy, new List<Mirror.SyncObject>());
        toy.Position = new UnityEngine.Vector3(1, 2, 3);
        toy.Rotation = new UnityEngine.Quaternion(0, 0, 0, 1);
        toy.Scale = new UnityEngine.Vector3(1, 1, 1);
        toy.MovementSmoothing = 60;
        toy.IsStatic = true;
        // 15.0 retyped PrimitiveType to AdminToys.PrimitiveToyType (same values);
        // assign by value through reflection so both layouts compile.
        var primitiveMember = (MemberInfo?)toyType.GetProperty("PrimitiveType")
            ?? toyType.GetField("PrimitiveType", BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance);
        var primitiveClr = primitiveMember is PropertyInfo primitiveProp
            ? primitiveProp.PropertyType
            : ((FieldInfo)primitiveMember!).FieldType;
        var primitiveValue = Enum.ToObject(primitiveClr, (int)UnityEngine.PrimitiveType.Cylinder);
        if (primitiveMember is PropertyInfo setterProp) setterProp.SetValue(toy, primitiveValue);
        else ((FieldInfo)primitiveMember!).SetValue(toy, primitiveValue);
        toy.MaterialColor = new UnityEngine.Color(0.5f, 0.25f, 1f, 1f);
        toy.PrimitiveFlags = (AdminToys.PrimitiveFlags)3;
        var serialize = typeof(Mirror.NetworkBehaviour).GetMethod("Serialize", BindingFlags.NonPublic | BindingFlags.Instance)!;
        toy.SetSyncVarDirtyBit(2 | 0x40);
        var toyDelta = new Mirror.NetworkWriter();
        serialize.Invoke(toy, new object[] { toyDelta, false });
        var toyAll = new Mirror.NetworkWriter();
        toy.SerializeSyncVars(toyAll, true);

        var list = new Mirror.SyncList<string>();
        list.Add("a");
        list.Add("bc");
        list.Insert(0, "z");
        list.RemoveAt(1);
        list[0] = "y";
        var listAll = new Mirror.NetworkWriter();
        list.OnSerializeAll(listAll);
        var listDelta = new Mirror.NetworkWriter();
        list.OnSerializeDelta(listDelta);
        list.Clear();
        var listCleared = new Mirror.NetworkWriter();
        list.OnSerializeDelta(listCleared);

        var pack = typeof(Mirror.NetworkMessages).GetMethod("Pack")!;
        string Packed<T>(T message) where T : struct
        {
            var w = new Mirror.NetworkWriter();
            pack.MakeGenericMethod(typeof(T)).Invoke(null, new object[] { message!, w });
            return Hex(w);
        }
        var packed = new List<string>
        {
            Packed(new Mirror.SceneMessage { sceneName = "Facility", sceneOperation = Mirror.SceneOperation.LoadAdditive, customHandling = true }),
            Packed(new Mirror.SpawnMessage
            {
                netId = 77, isLocalPlayer = true, isOwner = false, sceneId = 0x1122334455667788UL, assetId = 0xDEADBEEF,
                position = new UnityEngine.Vector3(1, 2, 3), rotation = new UnityEngine.Quaternion(0, 0.5f, 0, 0.5f),
                scale = new UnityEngine.Vector3(1, 1, 1), payload = new ArraySegment<byte>(new byte[] { 1, 2, 3 }),
            }),
            Packed(new Mirror.RpcMessage { netId = 5, componentIndex = 2, functionHash = 0xABCD, payload = new ArraySegment<byte>(new byte[] { 9 }) }),
            Packed(new Mirror.ChangeOwnerMessage { netId = 6, isOwner = true, isLocalPlayer = false }),
            Packed(new Mirror.EntityStateMessage { netId = 8, payload = new ArraySegment<byte>(new byte[0]) }),
            Packed(new Mirror.ReadyMessage()),
            Packed(new Mirror.ObjectDestroyMessage { netId = 99 }),
        };

        // AuthenticationResponse through the game's own serializer (internal constructor taking the
        // public key PEM).
        var keys = Cryptography.ECDSA.GenerateKeys(384);
        string pem = Cryptography.ECDSA.KeyToString(keys.Public);
        var ctor = typeof(CentralAuth.AuthenticationResponse).GetConstructor(BindingFlags.NonPublic | BindingFlags.Instance, null,
            new[] { typeof(SignedToken), typeof(SignedToken), typeof(string), typeof(string), typeof(byte[]), typeof(bool), typeof(bool) }, null)!;
        var serializeAuth = typeof(CentralAuth.AuthenticationResponseFunctions).GetMethod("SerializeAuthenticationResponse")!;
        string Auth(params object?[] args)
        {
            var w = new Mirror.NetworkWriter();
            serializeAuth.Invoke(null, new object[] { w, ctor.Invoke(args) });
            return Hex(w);
        }
        var authFull = Auth(new SignedToken("dG9rZW4=", "c2ln"), new SignedToken("YmFkZ2U=", "YnNpZw=="), pem, "ecdh pem", new byte[] { 1, 2, 3 }, true, false);
        var authMinimal = Auth(null, null, pem, null, null, false, true);

        File.WriteAllText(path, System.Text.Json.JsonSerializer.Serialize(new
        {
            generator = "litenet-harness mirror-vectors (game's Mirror.dll)",
            varuints = varuints.Select(v => v.ToString()).ToList(),
            varuint_hex = varuintHex,
            varints = varints.Select(v => v.ToString()).ToList(),
            varint_hex = varintHex,
            mixed_hex = Hex(mixed),
            batches_hex = batches,
            ping_hex = Hex(ping),
            toy_delta_hex = Hex(toyDelta),
            toy_all_hex = Hex(toyAll),
            list_all_hex = Hex(listAll),
            list_delta_hex = Hex(listDelta),
            list_cleared_hex = Hex(listCleared),
            packed_hex = packed,
            auth_public_key_pem = pem,
            auth_full_hex = authFull,
            auth_minimal_hex = authMinimal,
        }, new System.Text.Json.JsonSerializerOptions { WriteIndented = true }));
        Console.WriteLine($"wrote {path}");
        return 0;
    }
}
