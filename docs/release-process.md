# Release process

## Published Alpha 3 baseline

The existing `alpha3-pre` tag is immutable for this documentation update. The published commit, assets, sizes, binary hashes and validation scope are recorded in [Alpha 3 validation](alpha3-validation.md). Do not rebuild or replace the published artifacts just to change documentation. Do not change `main` or previous tags without explicit owner approval.

## Validate a future candidate

Use a clean checkout, the pinned Rust compiler and existing Cargo target for each platform. Keep private game data outside Git. Record actual commands, SHA, OS, fixture coverage and skipped tests; only rerun affected checks during development, then select an explicit release gate.

```sh
cargo fmt --all -- --check
git diff --check
cargo clippy --locked --workspace --all-targets --jobs 2 -- -D warnings
cargo test --locked --workspace --jobs 2
python -I tools/release/tests/test_package.py
cargo build --locked --release -p slrusted --jobs 2
```

Use `SLRUSTED_TEST_DATA` and `SLRUSTED_STRICT_FIXTURES=1` for the tests that support them. Run relevant private scenarios offline on each platform and original-client QA separately; do not claim skipped fixtures as passed. Exercise clean shutdown; inspect Linux ELF and dependencies using `file`, `readelf` and `ldd`. An untested platform must be identified in the release notes.

## Packaging tools: existing contract vs Alpha 3

The checked-in Python tools build native archives with `SLRusted-v{version}-{os}-x86_64` filenames and a rich per-platform manifest (`archive`, `binary`, `build_method`, compiler, source date). `verify.py` also checks a fixed internal root and allowlist. The published Alpha 3 uses `SLRusted-alpha3-...` names, compact `binary_sha256`, a Windows named root and Linux root-level contents with no internal manifest. The old verifier is not directly compatible. This is a known tooling gap; do not imply it has been resolved or edit the release manifest by hand to hide it.

For **the published Alpha 3**, compare the two archive SHA-256 values with the trusted `SHA256SUMS.txt`, compare internal binary hashes with the aggregate manifest and check the executable version locally. The source snapshot's four hashes were independently checked and match. See [installation](alpha-install.md).

For future packages made using the checked-in Python tool contract (not the published Alpha 3 layout), run on the relevant native platform:

```sh
python -I tools/release/package.py --out dist
python -I tools/release/verify.py smoke dist/ARCHIVE dist/PLATFORM.json --data /path/to/private/data
```

Replace `ARCHIVE` and `PLATFORM.json` with the actual produced filenames. `--skip-build` marks reused output as unverified. For matching full-format manifests and archives, collect the two platforms in a clean staging directory and combine with the actual workspace version and full Git SHA:

```sh
python -I tools/release/verify.py combine dist --version VERSION --commit COMMIT_SHA
```

`VERSION` and `COMMIT_SHA` are placeholders. The output is `release-manifest.json` and `SHA256SUMS.txt`. Do not reuse the previous Alpha's version or hash. Normalized archives alone do not guarantee reproducible binaries.

## Publish only with owner permission

Review the exact branch, dirty files and asset contents; exclude RARs, original game files, keys, caches, private fixtures, operator configuration, plugin builds and QA logs. Keep required license notices. Preserve Git SHA, archive and binary hashes, platform-specific validation and known issues. Push only the authorized branch and explicitly approved tag, use a prerelease and retain repository visibility. Do not silently merge to `main`. Verify the downloaded uploaded assets against the approved local hashes. A hash is integrity metadata, not a signature or proof of compilation from a source commit.
