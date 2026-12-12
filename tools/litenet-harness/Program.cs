// Runs the game's own LiteNetLib (inside Assembly-CSharp) as a reference peer for the Rust
// transport tests. Nothing else of the game is executed.
//
//   litenet-harness server            echo server; prints "port <n>", then one line per event
//   litenet-harness client <port>     connects to 127.0.0.1:<port> with "accept", runs the traffic
//                                     script against an echoing peer, prints "result ok|fail ..."
//   litenet-harness auth-vectors <out.json>
//                                     reference data for the preauthentication code: a fresh test
//                                     key pair signed with the game's Cryptography.ECDSA, and
//                                     payloads encoded with the game's NetDataWriter
//   litenet-harness ecdsa-verify <pem file> <data> <signature hex>
//                                     prints "true" or "false" (the game's ECDSA.VerifyBytes)
//   litenet-harness channel-vectors <our public key pem file> <count> <out.json>
//                                     the game's ECDH key exchanges with our key, and a message
//                                     encrypted with the game's AES under each derived key
//   litenet-harness central-verify <publickey.php response json file>
//                                     the game's check of a token key against its master key
//   litenet-harness mirror-vectors <out.json>
//                                     reference encodings from the game's Mirror.dll
//   litenet-harness aes-decrypt <key hex> <ciphertext hex>
//                                     prints the plaintext hex, or "error"
//
// Settings match SCP:SL's transport (6 channels, 5 ms update, 1 s ping, 5 s timeout).

using System.Reflection;
using LiteNetLib;

var managed = Environment.GetEnvironmentVariable("SL_MANAGED");
if (string.IsNullOrWhiteSpace(managed))
{
    Console.Error.WriteLine("Set SL_MANAGED to the game's Managed directory.");
    return 2;
}
AppDomain.CurrentDomain.AssemblyResolve += (_, e) =>
{
    var path = Path.Combine(managed, new AssemblyName(e.Name).Name + ".dll");
    return File.Exists(path) ? Assembly.LoadFrom(path) : null;
};

return args.FirstOrDefault() switch
{
    "server" => Harness.Server(),
    "client" when args.Length == 2 => Harness.Client(int.Parse(args[1])),
    "auth-vectors" when args.Length == 2 => AuthVectors.Write(args[1]),
    "channel-vectors" when args.Length == 4 => AuthVectors.Channel(File.ReadAllText(args[1]), int.Parse(args[2]), args[3]),
    "central-verify" when args.Length == 2 => AuthVectors.CentralVerify(File.ReadAllText(args[1])),
    "mirror-vectors" when args.Length == 2 => MirrorVectors.Write(args[1]),
    "aes-decrypt" when args.Length == 3 => AuthVectors.AesDecrypt(Convert.FromHexString(args[1]), Convert.FromHexString(args[2])),
    "ecdsa-verify" when args.Length == 4 => AuthVectors.Verify(File.ReadAllText(args[1]), args[2], Convert.FromHexString(args[3])),
    _ => Harness.Usage(),
};

static class Harness
{
    public static int Usage()
    {
        Console.Error.WriteLine("usage: litenet-harness server | client <port>");
        return 2;
    }

    static NetManager Create(EventBasedNetListener listener) => new(listener)
    {
        ChannelsCount = 6,
        UpdateTime = 5,
        PingInterval = 1000,
        DisconnectTimeout = 5000,
        ReconnectDelay = 1200,
        MaxConnectAttempts = 22,
        IPv6Enabled = false,
    };

    static void Out(string line)
    {
        Console.WriteLine(line);
        Console.Out.Flush();
    }

    public static int Server()
    {
        var listener = new EventBasedNetListener();
        var server = Create(listener);
        listener.ConnectionRequestEvent += request =>
        {
            var data = System.Text.Encoding.ASCII.GetString(request.Data.GetRemainingBytes());
            Out($"request {data}");
            switch (data)
            {
                case "accept": request.Accept(); break;
                case "reject": request.Reject(System.Text.Encoding.ASCII.GetBytes("go away")); break;
                default: request.RejectForce(System.Text.Encoding.ASCII.GetBytes("forced")); break;
            }
        };
        listener.PeerConnectedEvent += peer => Out($"connected {peer.Id}");
        listener.NetworkReceiveEvent += (peer, reader, channel, delivery) =>
        {
            var data = reader.GetRemainingBytes();
            peer.Send(data, 0, data.Length, channel, delivery); // echo on the same channel and delivery method
            reader.Recycle();
        };
        listener.PeerDisconnectedEvent += (peer, info) =>
            Out($"disconnected {info.Reason} {(info.AdditionalData.AvailableBytes > 0 ? Convert.ToHexString(info.AdditionalData.GetRemainingBytes()) : "")}".TrimEnd());
        server.Start(System.Net.IPAddress.Loopback, System.Net.IPAddress.IPv6Loopback, 0);
        Out($"port {server.LocalPort}");
        // Runs until killed by the test (or for at most 90 s).
        var deadline = DateTime.UtcNow.AddSeconds(90);
        while (DateTime.UtcNow < deadline)
        {
            server.PollEvents();
            Thread.Sleep(2);
        }
        server.Stop();
        return 0;
    }

    public static int Client(int port)
    {
        var listener = new EventBasedNetListener();
        var client = Create(listener);
        var script = new Script();
        NetPeer? server = null;
        bool connected = false, done = false;
        listener.PeerConnectedEvent += peer => { server = peer; connected = true; };
        listener.NetworkReceiveEvent += (peer, reader, channel, delivery) =>
        {
            script.Received(channel, delivery, reader.GetRemainingBytes());
            reader.Recycle();
        };
        listener.PeerDisconnectedEvent += (peer, info) => { Out($"disconnected {info.Reason}"); done = true; };
        client.Start();
        // Raw bytes: Connect(..., string key) would prefix the string with its length.
        var request = new LiteNetLib.Utils.NetDataWriter();
        var accept = System.Text.Encoding.ASCII.GetBytes("accept");
        request.Put(accept, 0, accept.Length);
        client.Connect("127.0.0.1", port, request);

        var deadline = DateTime.UtcNow.AddSeconds(60);
        bool sent = false;
        while (!done && DateTime.UtcNow < deadline)
        {
            client.PollEvents();
            if (connected && !sent)
            {
                script.Send(server!);
                sent = true;
            }
            if (sent && script.Complete())
            {
                Out($"result {script.Verdict()}");
                server!.Disconnect(System.Text.Encoding.ASCII.GetBytes("bye"));
                Thread.Sleep(500);
                client.PollEvents();
                client.Stop();
                return 0;
            }
            Thread.Sleep(2);
        }
        Out($"result fail timeout connected={connected} {script.Verdict()}");
        client.Stop();
        return 1;
    }
}

/// The traffic both sides exchange: indexed messages on every delivery method, plus fragments.
class Script
{
    public const int Count = 200;
    public static readonly (byte Channel, DeliveryMethod Delivery)[] Lanes =
    {
        (0, DeliveryMethod.ReliableOrdered),
        (4, DeliveryMethod.ReliableUnordered),
        (2, DeliveryMethod.Sequenced),
        (3, DeliveryMethod.ReliableSequenced),
        (1, DeliveryMethod.Unreliable),
    };
    const byte FragmentChannel = 5;
    const int FragmentEvery = 25;

    readonly Dictionary<(byte, DeliveryMethod), List<byte[]>> _received = new();

    public static byte[] Message(int i, int len)
    {
        var m = new byte[4 + len];
        BitConverter.GetBytes(i).CopyTo(m, 0);
        for (int k = 0; k < len; k++) m[4 + k] = (byte)(k ^ i);
        return m;
    }

    static int Small(int i) => i % 50;
    static int Large(int i) => 6000 + i * 40;

    public void Send(NetPeer peer)
    {
        for (int i = 0; i < Count; i++)
        {
            foreach (var (channel, delivery) in Lanes)
                Send(peer, Message(i, Small(i)), channel, delivery);
            if (i % FragmentEvery == 0)
                Send(peer, Message(i, Large(i)), FragmentChannel, DeliveryMethod.ReliableOrdered);
        }
    }

    // The array overload; the span ones need the game's mscorlib types.
    static void Send(NetPeer peer, byte[] data, byte channel, DeliveryMethod delivery) =>
        peer.Send(data, 0, data.Length, channel, delivery);

    public void Received(byte channel, DeliveryMethod delivery, byte[] data)
    {
        lock (_received)
        {
            if (!_received.TryGetValue((channel, delivery), out var list)) _received[(channel, delivery)] = list = new();
            list.Add(data);
        }
    }

    List<byte[]> Got(byte channel, DeliveryMethod d) => _received.TryGetValue((channel, d), out var l) ? l : new();

    public bool Complete() =>
        Got(0, DeliveryMethod.ReliableOrdered).Count == Count
        && Got(4, DeliveryMethod.ReliableUnordered).Count == Count
        && Got(FragmentChannel, DeliveryMethod.ReliableOrdered).Count == Count / FragmentEvery;

    public string Verdict()
    {
        var problems = new List<string>();
        var ordered = Got(0, DeliveryMethod.ReliableOrdered);
        if (ordered.Count != Count || ordered.Where((m, i) => !m.SequenceEqual(Message(i, Small(i)))).Any())
            problems.Add($"reliable-ordered({ordered.Count})");
        var unordered = Got(4, DeliveryMethod.ReliableUnordered).Select(m => BitConverter.ToInt32(m, 0)).ToHashSet();
        if (unordered.Count != Count) problems.Add($"reliable-unordered({unordered.Count})");
        var fragments = Got(FragmentChannel, DeliveryMethod.ReliableOrdered);
        var expected = Enumerable.Range(0, Count).Where(i => i % FragmentEvery == 0).Select(i => Message(i, Large(i))).ToList();
        if (fragments.Count != expected.Count || fragments.Where((m, k) => !m.SequenceEqual(expected[k])).Any())
            problems.Add($"fragments({fragments.Count})");
        foreach (var d in new[] { DeliveryMethod.Sequenced, DeliveryMethod.ReliableSequenced })
        {
            var ch = d == DeliveryMethod.Sequenced ? (byte)2 : (byte)3;
            var ids = Got(ch, d).Select(m => BitConverter.ToInt32(m, 0)).ToList();
            if (ids.Zip(ids.Skip(1)).Any(p => p.First >= p.Second)) problems.Add($"{d}-order");
        }
        // Unreliable packets carry no channel: they always arrive on channel 0.
        if (Got(0, DeliveryMethod.Unreliable).Count == 0) problems.Add("unreliable(0)");
        return problems.Count == 0 ? "ok" : "fail " + string.Join(" ", problems);
    }
}

static class AuthVectors
{
    public static int Write(string path)
    {
        var keys = Cryptography.ECDSA.GenerateKeys(384);
        var pem = new StringWriter();
        var pemWriter = new Org.BouncyCastle.OpenSsl.PemWriter(pem);
        pemWriter.WriteObject(keys.Public);
        pemWriter.Writer.Flush();

        string[] messages = { "76561198000000000@steam;0;PL;1762400000", "test@northwood;34;US;0", "", "zażółć@discord;127;DE;9999999999" };
        var signatures = messages.Select(m => Convert.ToHexString(Sign(m, keys.Private))).ToList();

        // A full preauth request as the client builds it (field order from the server's parser).
        var w = new LiteNetLib.Utils.NetDataWriter();
        Put(w, (byte)0);           // client type: game client
        Put(w, (byte)15); Put(w, (byte)0); Put(w, (byte)0);
        Put(w, false); // backward compatibility flag (15.0 has none against 15.0.0)
        Put(w, 0);                 // challenge id
        Put(w, "76561198000000000@steam");
        Put(w, 1762400000L);
        Put(w, (byte)0);
        Put(w, "PL");
        var sig = Sign(messages[0], keys.Private);
        typeof(LiteNetLib.Utils.NetDataWriter).GetMethod("PutBytesWithLength", new[] { typeof(byte[]), typeof(int), typeof(ushort) })!
            .Invoke(w, new object[] { sig, 0, (ushort)sig.Length });
        Put(w, "");                // empty string edge case
        var request = Convert.ToHexString(w.CopyData());

        var json = System.Text.Json.JsonSerializer.Serialize(new
        {
            generator = "litenet-harness auth-vectors (game's Cryptography.ECDSA + NetDataWriter)",
            public_key_pem = pem.ToString(),
            messages,
            signatures,
            request_hex = request,
            request_signature_hex = Convert.ToHexString(sig),
        }, new System.Text.Json.JsonSerializerOptions { WriteIndented = true });
        File.WriteAllText(path, json);
        Console.WriteLine($"wrote {path}");
        return 0;
    }

    public static int Verify(string pem, string data, byte[] signature)
    {
        var key = Cryptography.ECDSA.PublicKeyFromString(pem);
        var verify = typeof(Cryptography.ECDSA).GetMethod("VerifyBytes",
            new[] { typeof(string), typeof(byte[]), typeof(Org.BouncyCastle.Crypto.AsymmetricKeyParameter) })!;
        Console.WriteLine((bool)verify.Invoke(null, new object[] { data, signature, key })! ? "true" : "false");
        return 0;
    }

    public static int Channel(string ourPem, int count, string path)
    {
        var ours = Cryptography.ECDSA.PublicKeyFromString(ourPem);
        var random = new Org.BouncyCastle.Security.SecureRandom();
        var exchanges = new List<object>();
        for (int i = 0; i < count; i++)
        {
            var keys = Cryptography.ECDH.GenerateKeys(384);
            var agreement = Cryptography.ECDH.Init(keys);
            var key = Cryptography.ECDH.DeriveKey(agreement, ours);
            var plaintext = System.Text.Encoding.UTF8.GetBytes($"message {i} from the game");
            var encrypt = typeof(Cryptography.AES).GetMethod("AesGcmEncrypt",
                new[] { typeof(byte[]), typeof(byte[]), typeof(Org.BouncyCastle.Security.SecureRandom), typeof(int), typeof(int) })!;
            var ciphertext = (byte[])encrypt.Invoke(null, new object[] { plaintext, key, random, 0, 0 })!;
            exchanges.Add(new
            {
                game_public_key_pem = Cryptography.ECDSA.KeyToString(keys.Public),
                derived_key_hex = Convert.ToHexString(key),
                plaintext_hex = Convert.ToHexString(plaintext),
                ciphertext_hex = Convert.ToHexString(ciphertext),
            });
        }
        File.WriteAllText(path, System.Text.Json.JsonSerializer.Serialize(new { exchanges }));
        return 0;
    }

    public static int CentralVerify(string json)
    {
        // Parsed with the game's own JSON code, as RefreshPublicKey does.
        var responseType = typeof(CentralServerKeyCache).Assembly.GetType("PublicKeyResponse")!;
        var fromJson = typeof(CentralServerKeyCache).Assembly.GetType("JsonSerialize")!.GetMethods()
            .First(m => m.Name == "FromJson" && m.IsGenericMethodDefinition && m.GetParameters().Length == 1 && m.GetParameters()[0].ParameterType == typeof(string))
            .MakeGenericMethod(responseType);
        var response = fromJson.Invoke(null, new object[] { json })!;
        var key = (string)responseType.GetField("key")!.GetValue(response)!;
        var signature = (string)responseType.GetField("signature")!.GetValue(response)!;
        Console.WriteLine($"key has CR: {key.Contains((char)13)}");
        var master = (Org.BouncyCastle.Crypto.AsymmetricKeyParameter)typeof(CentralServerKeyCache)
            .GetField("MasterKey", BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Static)!.GetValue(null)!;
        var verify = typeof(Cryptography.ECDSA).GetMethod("Verify",
            new[] { typeof(string), typeof(string), typeof(Org.BouncyCastle.Crypto.AsymmetricKeyParameter) })!;
        Console.WriteLine((bool)verify.Invoke(null, new object[] { key, signature, master })! ? "true" : "false");
        return 0;
    }

    public static int AesDecrypt(byte[] key, byte[] ciphertext)
    {
        try
        {
            var decrypt = typeof(Cryptography.AES).GetMethod("AesGcmDecrypt", new[] { typeof(byte[]), typeof(byte[]), typeof(int), typeof(int) })!;
            Console.WriteLine(Convert.ToHexString((byte[])decrypt.Invoke(null, new object[] { ciphertext, key, 0, 0 })!));
        }
        catch
        {
            Console.WriteLine("error");
        }
        return 0;
    }

    // NetDataWriter.Put(T), picked by exact parameter type (see Sign).
    static void Put<T>(LiteNetLib.Utils.NetDataWriter w, T value)
    {
        var method = typeof(LiteNetLib.Utils.NetDataWriter).GetMethod("Put", new[] { typeof(T) })
            ?? typeof(LiteNetLib.Utils.NetDataWriter).GetMethods().First(m => m.Name == "Put" && m.GetParameters().Length == 2 && m.GetParameters()[0].ParameterType == typeof(T));
        var parameters = method.GetParameters().Length == 2 ? new object[] { value!, 0 } : new object[] { value! };
        method.Invoke(w, parameters);
    }

    // ECDSA.SignBytes(string, key), picked by exact signature: overload resolution would need the
    // span types of the game's mscorlib.
    static byte[] Sign(string data, Org.BouncyCastle.Crypto.AsymmetricKeyParameter key)
    {
        var sign = typeof(Cryptography.ECDSA).GetMethod("SignBytes",
            new[] { typeof(string), typeof(Org.BouncyCastle.Crypto.AsymmetricKeyParameter) })!;
        return (byte[])sign.Invoke(null, new object[] { data, key })!;
    }
}
