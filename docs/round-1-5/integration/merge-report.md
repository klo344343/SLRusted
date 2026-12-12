# Merge report

The six original commits were merged, preserving both parents:

| Source | Merge commit |
| --- | --- |
| SLForge `33b8e52` | `14e6d27` |
| Dirty tracking `1b77fa3` | `daa138d` |
| Replication `78dad10` | `148e9ef` |
| Profiling `94c9e3b` | `573b0a0` |
| Physics `610eb7e` | `23a1ef1` |
| Runtime `db54105` | `8d9a149` |

The `World` conflict retained both lifecycle epoch and replication revision. The UDP conflict
retained both send profiling and flush counters. Historical branch reports remain unchanged and
must not be interpreted as independent acceptance of the integrated version.
