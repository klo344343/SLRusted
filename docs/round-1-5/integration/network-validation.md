# Network validation

Mirror's checked constructor accepts MTUs from 15 bytes (timestamp, message length and message ID
plus channel header) through the fixed 1024-byte LiteNetLib transport MTU. Invalid sizes and
channels are handled safely by the size calculation; `new` intentionally panics on invalid
programmatic configuration while `try_new` returns an error. Tests cover zero, MTU 11, minimum,
maximum, oversized values and invalid channel. The production transport uses fixed MTU 1024;
small Mirror thresholds are synthetic and do not configure the transport's fragmentation MTU.

Packed and owned broadcasts have differential tests for observers, lifecycle churn and oversized
payloads. These are in-process tests, not a real-client wire acceptance or a proof of all ordering
cases. UDP budget tests cover bounded polling and flush progress. A loopback burst benchmark
returned all 6,400 protocol-rejection replies per run; it does not model authenticated clients
or establish production packet-delivery equivalence. See `benchmark-comparison.md`.
