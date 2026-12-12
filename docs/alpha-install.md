# Install SLRusted Alpha 3

This experimental release targets SCP: Secret Laboratory **14.2.9** only. Windows and Linux x86_64 builds are available to authorized users of the private repository. Use a regular user account and an isolated writable directory. Not for production use.

## Verify and unpack

Download the native archive and the separately published `SHA256SUMS.txt` and `release-manifest.json`. Check the expected hashes in [Alpha 3 validation](alpha3-validation.md) against the trusted release. Do not mix archive versions or trust a hash provided by an untrusted source as proof of authenticity.

Windows:

```powershell
Get-FileHash .\SLRusted-alpha3-windows-x86_64.zip -Algorithm SHA256
Expand-Archive .\SLRusted-alpha3-windows-x86_64.zip -DestinationPath .\alpha3
Set-Location .\alpha3\SLRusted-alpha3-windows-x86_64
Get-FileHash .\slrusted.exe -Algorithm SHA256
.\slrusted.exe --version
```

Linux:

```sh
sha256sum SLRusted-alpha3-linux-x86_64.tar.gz
mkdir -p alpha3-linux
tar -xzf SLRusted-alpha3-linux-x86_64.tar.gz -C alpha3-linux
cd alpha3-linux
sha256sum slrusted
./slrusted --version
```

The Linux archive contains files at its root, whereas Windows includes a named directory. The Linux archive has no internal manifest; keep the separately downloaded aggregate one. The Alpha 3 Linux ELF references glibc symbols through `GLIBC_2.35` and requires the system GCC runtime (`libgcc_s.so.1`), `libm` and `libc`. Ubuntu 24.04 was the native build runner. This is a loader requirement, not an assurance of compatibility with all distributions. The disabled managed host requires no .NET runtime. For missing Windows MSVC runtime libraries, use the x64 Microsoft Visual C++ Redistributable.

## Generate private game data

Use the source checkout corresponding to the manifest and the `SCPSL_Data` folder of an authorized 14.2.9 dedicated-server installation. The installed Steam version may differ. Extraction requires the .NET 8 SDK, Python, UnityPy and TypeTreeGeneratorAPI.

From the source checkout on Windows:

```powershell
$slData = 'C:/Program Files (x86)/Steam/steamapps/common/SCP Secret Laboratory Dedicated Server/SCPSL_Data'
dotnet run -c Release --project tools/schema-extract -- "$slData/Managed" data/schema/schema.json
python -I -m venv tools/asset-extract/.venv
$assetPython = './tools/asset-extract/.venv/Scripts/python.exe'
& $assetPython -I -m pip install UnityPy TypeTreeGeneratorAPI
& $assetPython -I tools/asset-extract/extract.py $slData data/world
foreach ($set in 'lockers','seasonal','chopper','colliders','roles') {
    & $assetPython -I tools/asset-extract/extract.py $slData data/world $set
}
```

Linux (set `SL_DATA` to your own 14.2.9 `SCPSL_Data` path):

```sh
dotnet run -c Release --project tools/schema-extract -- "$SL_DATA/Managed" data/schema/schema.json
python3 -I -m venv tools/asset-extract/.venv
asset_python=tools/asset-extract/.venv/bin/python
"$asset_python" -I -m pip install UnityPy TypeTreeGeneratorAPI
"$asset_python" -I tools/asset-extract/extract.py "$SL_DATA" data/world
for target in lockers seasonal chopper colliders roles; do
    "$asset_python" -I tools/asset-extract/extract.py "$SL_DATA" data/world "$target"
done
```

Copy the locally generated `data/schema` and `data/world` directories to the installation, preserving filenames and case. Additional private Oracle fixtures can support QA but are not part of the distribution. If startup reports missing PitKiller or flamingo metadata, regenerate the affected extraction. For Alpha 3 door and firearm changes, use the current `identities.json` and `items.json` rather than older cached copies. Keep extracted data, original binaries, keys and recordings private.

## Run offline

Windows:

```powershell
Copy-Item slrusted.example.toml slrusted.toml
.\start-server.cmd --tickrate 120 --seed 409001262
```

Linux:

```sh
cp slrusted.example.toml slrusted.toml
./start-server.sh --tickrate 120 --seed 409001262
```

Only copy the example on first setup; do not overwrite operator edits. The example disables online authentication, listing and refresh, and the launcher forces IPv4 loopback and portable `AppData`. Source defaults differ; do not run without the offline config for private QA. Use an offline 14.2.9 client, Direct Connect `127.0.0.1:7777`. Expect facility initialization, offline mode and a loopback UDP listening message. Type `quit` in the console to stop; on Linux Ctrl+C/SIGTERM are also supported. The 120 TPS setting is used for owner QA; default config is 60 TPS and higher rates are not guaranteed under load.

First launch prepares per-port administration files and SLForge directories. See [configuration](vanilla-configuration.md) and [SLForge installation](slforge-installation.md) in the source checkout. Keep the optional host disabled unless testing trusted managed code. Linux also includes a systemd unit for an explicitly configured service account, `/opt/slrusted` installation, `/etc/slrusted/slrusted.toml` and `/var/lib/slrusted` state; review paths and offline config before enabling it. Public deployment is outside supported Alpha scope.

See the source repository's [client QA](../CLIENT_QA_REQUIRED.md) for recording test results. Linux private preflight has not been run on the released Alpha 3.
