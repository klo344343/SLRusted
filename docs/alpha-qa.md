# Alpha original-client acceptance

The active Alpha 3 checklist is [CLIENT_QA_REQUIRED.md](../CLIENT_QA_REQUIRED.md). The [validation record](alpha3-validation.md) identifies accepted cases by revision. Do not repeat successful cases merely because this file was formerly a generic checklist; retest when affected or as part of a defined stabilization gate.

Use an isolated offline 14.2.9 client on loopback. Record the server version and SHA, binary hash, OS, map seed, TPS, exact expected/actual behavior and sanitized logs. Additional clients are necessary for observer, late-join, reconnect, intercom and voice scenarios. Record PASS, FAIL and NOT TESTED separately. Never publish private captures or original game data.

For broader administration, exercise first-start config and per-port/shared layouts, cross-platform BOM/CRLF handling, live reload, permissions, disabled managed host without .NET, trusted managed plugin fixtures where enabled, and clean shutdown. Dynamic native modules are not accepted as a supported Alpha feature. See [historical detailed QA](history/pre-documentation-CLIENT_QA_REQUIRED.md) for older role-specific cases.
