# Benchmark comparison

Median of five per-run metrics, after one warmup per side; every pair alternates A/B order.
Baseline is `4c86cfe49e404c36749c2d40037a5a2f30a1f383`; candidate production code is
`224bae93c006d35173320e4547d0dfb76fefebb0`, with the common benchmark harnesses in this
integration. The 348 individual runs (29 cases, 12 runs each) completed with exit code zero.
Raw JSONL, binary hashes, output and process measurements are at
`D:\SLRusted-round15-measurements-final\paired-runs.jsonl` on the test machine. Evidence matches
are limited workload smoke checks, not proof of full equivalence.

Notable results and limitations:

- The idle and active door/Tesla/generator workloads reduced counted allocations from 180,700
  to 1,100 and 182,406 to 3,334 respectively. These are allocations inside the instrumented loop,
  not whole-process allocation counts. Their SyncVar fingerprints matched.
- Packed replication at 950 objects/20 observers/10% dirty had p50 893.2 → 729.1 µs, but p99
  1,107.6 → 1,384.1 µs. Candidate p99 varied from 789.0 to 1,496.7 µs across five pairs;
  this is a measured tail regression with high variability, not a proven causal attribution.
  Owned replication at 950 objects/40 observers/100% dirty had p50 10.743 → 11.569 ms
  (+7.7%) and p95 12.826 → 13.889 ms (+8.3%); all five candidate p50 values exceeded baseline.
  Investigate under longer, production-like workloads before treating these as resolved.
- For Session with physics, batched bytes varied within each side as well as between sides
  (A 1,542,144–1,558,527; B 1,549,991–1,563,249 over 300 ticks). The final object count
  matched, but the workload is not proven equivalent; do not interpret the latency comparison
  as a controlled speedup. Fingerprints also do not prove physics equivalence to the game.
- Active profiling's Session p95 median was 128 → 181 µs versus feature-off, with five complete
  reports and zero dropped samples. Feature-on/inactive p95 was 181 → 181 µs in its paired
  comparison. These histogram values are coarse and should not be read as precise overhead.
- The UDP workload is real loopback protocol-rejection traffic, not authenticated gameplay. The
  FFI case is a prototype round trip, not production managed event dispatch. Ownership churn,
  full process allocations, production managed-callback overhead and real-client wire acceptance
  were not measured. CPU sampling can miss very short processes; see methodology and raw data.

| Scenario | Metric | Baseline / off | Candidate / on | Unit | Evidence |
| --- | --- | ---: | ---: | --- | --- |
| physics-queries-dynamics | wall_ns | 14406494100 | 14181511500 | ns | match |
| physics-queries-dynamics | cpu_ns | 9265625000 | 9234375000 | ns | match |
| physics-queries-dynamics | peak_rss_bytes | 167731200 | 167510016 | bytes | match |
| physics-queries-dynamics | bodies_0_settled_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 390 | 410 | ns | match |
| physics-queries-dynamics | bodies_0_settled_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 400 | 400 | ns | match |
| physics-queries-dynamics | bodies_0_settled_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 700 | 700 | ns | match |
| physics-queries-dynamics | bodies_0_settled_physics_mean_ns | 40 | 40 | ns | match |
| physics-queries-dynamics | bodies_0_settled_physics_p95_ns | 100 | 100 | ns | match |
| physics-queries-dynamics | bodies_0_settled_physics_p99_ns | 100 | 100 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 13520 | 10470 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 32100 | 31200 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 144900 | 161400 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_physics_mean_ns | 243940 | 239400 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_physics_p95_ns | 869800 | 778500 | ns | match |
| physics-queries-dynamics | bodies_100_impulse_physics_p99_ns | 1361800 | 1369100 | ns | match |
| physics-queries-dynamics | bodies_100_moving_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 23600 | 20990 | ns | match |
| physics-queries-dynamics | bodies_100_moving_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 138500 | 135300 | ns | match |
| physics-queries-dynamics | bodies_100_moving_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 179800 | 169200 | ns | match |
| physics-queries-dynamics | bodies_100_moving_physics_mean_ns | 599120 | 630110 | ns | match |
| physics-queries-dynamics | bodies_100_moving_physics_p95_ns | 906200 | 975300 | ns | match |
| physics-queries-dynamics | bodies_100_moving_physics_p99_ns | 1263600 | 1278600 | ns | match |
| physics-queries-dynamics | bodies_200_moving_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 48550 | 42620 | ns | match |
| physics-queries-dynamics | bodies_200_moving_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 272000 | 267400 | ns | match |
| physics-queries-dynamics | bodies_200_moving_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 333200 | 336000 | ns | match |
| physics-queries-dynamics | bodies_200_moving_physics_mean_ns | 1215360 | 1229940 | ns | match |
| physics-queries-dynamics | bodies_200_moving_physics_p95_ns | 1679500 | 1760600 | ns | match |
| physics-queries-dynamics | bodies_200_moving_physics_p99_ns | 2247900 | 2188300 | ns | match |
| physics-queries-dynamics | bodies_200_settled_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 6880 | 1540 | ns | match |
| physics-queries-dynamics | bodies_200_settled_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 8800 | 1600 | ns | match |
| physics-queries-dynamics | bodies_200_settled_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 14100 | 1900 | ns | match |
| physics-queries-dynamics | bodies_200_settled_physics_mean_ns | 40 | 30 | ns | match |
| physics-queries-dynamics | bodies_200_settled_physics_p95_ns | 100 | 100 | ns | match |
| physics-queries-dynamics | bodies_200_settled_physics_p99_ns | 200 | 100 | ns | match |
| physics-queries-dynamics | bodies_500_moving_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 132550 | 115530 | ns | match |
| physics-queries-dynamics | bodies_500_moving_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 697500 | 684100 | ns | match |
| physics-queries-dynamics | bodies_500_moving_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 805200 | 810600 | ns | match |
| physics-queries-dynamics | bodies_500_moving_physics_mean_ns | 2696500 | 2705520 | ns | match |
| physics-queries-dynamics | bodies_500_moving_physics_p95_ns | 3719500 | 3757600 | ns | match |
| physics-queries-dynamics | bodies_500_moving_physics_p99_ns | 4529500 | 4904900 | ns | match |
| physics-queries-dynamics | bodies_500_settled_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 15160 | 3940 | ns | match |
| physics-queries-dynamics | bodies_500_settled_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 19900 | 6200 | ns | match |
| physics-queries-dynamics | bodies_500_settled_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 26000 | 11500 | ns | match |
| physics-queries-dynamics | bodies_500_settled_physics_mean_ns | 6880 | 6840 | ns | match |
| physics-queries-dynamics | bodies_500_settled_physics_p95_ns | 42000 | 43400 | ns | match |
| physics-queries-dynamics | bodies_500_settled_physics_p99_ns | 59600 | 58200 | ns | match |
| physics-queries-dynamics | bodies_50_moving_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 10800 | 8930 | ns | match |
| physics-queries-dynamics | bodies_50_moving_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 67700 | 65300 | ns | match |
| physics-queries-dynamics | bodies_50_moving_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 81900 | 79100 | ns | match |
| physics-queries-dynamics | bodies_50_moving_physics_mean_ns | 288650 | 282340 | ns | match |
| physics-queries-dynamics | bodies_50_moving_physics_p95_ns | 423800 | 387000 | ns | match |
| physics-queries-dynamics | bodies_50_moving_physics_p99_ns | 528200 | 474100 | ns | match |
| physics-queries-dynamics | bodies_50_settled_mirror_snapshot_rpc_and_batching_one_observer_mean_ns | 1870 | 660 | ns | match |
| physics-queries-dynamics | bodies_50_settled_mirror_snapshot_rpc_and_batching_one_observer_p95_ns | 2000 | 700 | ns | match |
| physics-queries-dynamics | bodies_50_settled_mirror_snapshot_rpc_and_batching_one_observer_p99_ns | 3400 | 1000 | ns | match |
| physics-queries-dynamics | bodies_50_settled_physics_mean_ns | 40 | 30 | ns | match |
| physics-queries-dynamics | bodies_50_settled_physics_p95_ns | 100 | 100 | ns | match |
| physics-queries-dynamics | bodies_50_settled_physics_p99_ns | 100 | 100 | ns | match |
| physics-queries-dynamics | door_toggles_and_moving_elevator_carrying_a_pickup_mean_ns | 20100 | 21060 | ns | match |
| physics-queries-dynamics | door_toggles_and_moving_elevator_carrying_a_pickup_p95_ns | 27700 | 26900 | ns | match |
| physics-queries-dynamics | door_toggles_and_moving_elevator_carrying_a_pickup_p99_ns | 34700 | 33600 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_0_legacy_sweeps_mean_ns | 87920 | 79260 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_0_legacy_sweeps_p95_ns | 126800 | 119700 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_0_legacy_sweeps_p99_ns | 168400 | 153600 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_100_legacy_sweeps_mean_ns | 397540 | 367950 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_100_legacy_sweeps_p95_ns | 539300 | 429100 | ns | match |
| physics-queries-dynamics | queries_kinematic_pose_100_legacy_sweeps_p99_ns | 722300 | 529700 | ns | match |
| profiling-session-20-active | p50_ns | 128000 | 128000 | ns | match |
| profiling-session-20-active | p95_ns | 128000 | 181000 | ns | match |
| profiling-session-20-active | p99_ns | 181000 | 223700 | ns | match |
| profiling-session-20-active | max_ns | 208100 | 223700 | ns | match |
| profiling-session-20-active | wall_ns | 135258500 | 148696700 | ns | match |
| profiling-session-20-active | cpu_ns | 125000000 | 140625000 | ns | match |
| profiling-session-20-active | peak_rss_bytes | 30101504 | 30068736 | bytes | match |
| profiling-session-20-active | batched_bytes | 1638960 | 1638960 | bytes | match |
| profiling-session-20-inactive | p50_ns | 128000 | 128000 | ns | match |
| profiling-session-20-inactive | p95_ns | 181000 | 181000 | ns | match |
| profiling-session-20-inactive | p99_ns | 181000 | 181000 | ns | match |
| profiling-session-20-inactive | max_ns | 231100 | 198000 | ns | match |
| profiling-session-20-inactive | wall_ns | 136749400 | 135852700 | ns | match |
| profiling-session-20-inactive | cpu_ns | 125000000 | 140625000 | ns | match |
| profiling-session-20-inactive | peak_rss_bytes | 30023680 | 30044160 | bytes | match |
| profiling-session-20-inactive | batched_bytes | 1638960 | 1638960 | bytes | match |
| replication-owned-950-40-0 | p50_ns | 430200 | 5300 | ns | match |
| replication-owned-950-40-0 | p95_ns | 553700 | 7900 | ns | match |
| replication-owned-950-40-0 | p99_ns | 621200 | 10700 | ns | match |
| replication-owned-950-40-0 | max_ns | 648500 | 11600 | ns | match |
| replication-owned-950-40-0 | wall_ns | 127621100 | 64786700 | ns | match |
| replication-owned-950-40-0 | cpu_ns | 109375000 | 62500000 | ns | match |
| replication-owned-950-40-0 | peak_rss_bytes | 8785920 | 8863744 | bytes | match |
| replication-owned-950-40-0 | messages | 0 | 0 | count | match |
| replication-owned-950-40-0 | bytes | 0 | 0 | bytes | match |
| replication-owned-950-40-1 | p50_ns | 572100 | 206700 | ns | match |
| replication-owned-950-40-1 | p95_ns | 927100 | 243800 | ns | match |
| replication-owned-950-40-1 | p99_ns | 1055400 | 260800 | ns | match |
| replication-owned-950-40-1 | max_ns | 1373800 | 262600 | ns | match |
| replication-owned-950-40-1 | wall_ns | 149000700 | 96547800 | ns | match |
| replication-owned-950-40-1 | cpu_ns | 140625000 | 93750000 | ns | match |
| replication-owned-950-40-1 | peak_rss_bytes | 8843264 | 8863744 | bytes | match |
| replication-owned-950-40-1 | messages | 40000 | 40000 | count | match |
| replication-owned-950-40-1 | bytes | 1440000 | 1440000 | bytes | match |
| replication-owned-950-40-10 | p50_ns | 1478900 | 1197600 | ns | match |
| replication-owned-950-40-10 | p95_ns | 1880900 | 1645000 | ns | match |
| replication-owned-950-40-10 | p99_ns | 2693600 | 2153000 | ns | match |
| replication-owned-950-40-10 | max_ns | 2850300 | 2213500 | ns | match |
| replication-owned-950-40-10 | wall_ns | 252632800 | 222716500 | ns | match |
| replication-owned-950-40-10 | cpu_ns | 265625000 | 218750000 | ns | match |
| replication-owned-950-40-10 | peak_rss_bytes | 8802304 | 8863744 | bytes | match |
| replication-owned-950-40-10 | messages | 380000 | 380000 | count | match |
| replication-owned-950-40-10 | bytes | 13680000 | 13680000 | bytes | match |
| replication-owned-950-40-100 | p50_ns | 10743200 | 11569200 | ns | match |
| replication-owned-950-40-100 | p95_ns | 12826000 | 13889300 | ns | match |
| replication-owned-950-40-100 | p99_ns | 15768600 | 15478800 | ns | match |
| replication-owned-950-40-100 | max_ns | 16662500 | 16977300 | ns | match |
| replication-owned-950-40-100 | wall_ns | 1421778600 | 1488002400 | ns | match |
| replication-owned-950-40-100 | cpu_ns | 1421875000 | 1468750000 | ns | match |
| replication-owned-950-40-100 | peak_rss_bytes | 8773632 | 8859648 | bytes | match |
| replication-owned-950-40-100 | messages | 3800000 | 3800000 | count | match |
| replication-owned-950-40-100 | bytes | 136800000 | 136800000 | bytes | match |
| replication-owned-950-40-50 | p50_ns | 5937800 | 5957300 | ns | match |
| replication-owned-950-40-50 | p95_ns | 7413700 | 6885500 | ns | match |
| replication-owned-950-40-50 | p99_ns | 10387200 | 7717800 | ns | match |
| replication-owned-950-40-50 | max_ns | 11580000 | 10501600 | ns | match |
| replication-owned-950-40-50 | wall_ns | 818736800 | 819625000 | ns | match |
| replication-owned-950-40-50 | cpu_ns | 812500000 | 812500000 | ns | match |
| replication-owned-950-40-50 | peak_rss_bytes | 8753152 | 8802304 | bytes | match |
| replication-owned-950-40-50 | messages | 1900000 | 1900000 | count | match |
| replication-owned-950-40-50 | bytes | 68400000 | 68400000 | bytes | match |
| replication-packed-950-100-10 | p50_ns | 4926000 | 3833300 | ns | match |
| replication-packed-950-100-10 | p95_ns | 5875300 | 4844100 | ns | match |
| replication-packed-950-100-10 | p99_ns | 7299100 | 5855800 | ns | match |
| replication-packed-950-100-10 | max_ns | 8479400 | 6493700 | ns | match |
| replication-packed-950-100-10 | wall_ns | 766105900 | 630949300 | ns | match |
| replication-packed-950-100-10 | cpu_ns | 750000000 | 625000000 | ns | match |
| replication-packed-950-100-10 | peak_rss_bytes | 14946304 | 14946304 | bytes | match |
| replication-packed-950-100-10 | messages | 950000 | 950000 | count | match |
| replication-packed-950-100-10 | bytes | 34200000 | 34200000 | bytes | match |
| replication-packed-950-100-10 | batches | 20000 | 20000 | count | match |
| replication-packed-950-100-10 | wire_bytes | 35395000 | 35395000 | bytes | match |
| replication-packed-950-20-10 | p50_ns | 893200 | 729100 | ns | match |
| replication-packed-950-20-10 | p95_ns | 1015400 | 823400 | ns | match |
| replication-packed-950-20-10 | p99_ns | 1107600 | 1384100 | ns | match |
| replication-packed-950-20-10 | max_ns | 1190900 | 1427900 | ns | match |
| replication-packed-950-20-10 | wall_ns | 147954400 | 126911800 | ns | match |
| replication-packed-950-20-10 | cpu_ns | 140625000 | 125000000 | ns | match |
| replication-packed-950-20-10 | peak_rss_bytes | 6737920 | 6746112 | bytes | match |
| replication-packed-950-20-10 | messages | 190000 | 190000 | count | match |
| replication-packed-950-20-10 | bytes | 6840000 | 6840000 | bytes | match |
| replication-packed-950-20-10 | batches | 4000 | 4000 | count | match |
| replication-packed-950-20-10 | wire_bytes | 7079000 | 7079000 | bytes | match |
| replication-packed-950-40-0 | p50_ns | 475600 | 38500 | ns | match |
| replication-packed-950-40-0 | p95_ns | 813200 | 53400 | ns | match |
| replication-packed-950-40-0 | p99_ns | 876300 | 67800 | ns | match |
| replication-packed-950-40-0 | max_ns | 900300 | 68700 | ns | match |
| replication-packed-950-40-0 | wall_ns | 137538900 | 75721100 | ns | match |
| replication-packed-950-40-0 | cpu_ns | 125000000 | 62500000 | ns | match |
| replication-packed-950-40-0 | peak_rss_bytes | 8867840 | 8871936 | bytes | match |
| replication-packed-950-40-0 | messages | 0 | 0 | count | match |
| replication-packed-950-40-0 | bytes | 0 | 0 | bytes | match |
| replication-packed-950-40-0 | batches | 4000 | 4000 | count | match |
| replication-packed-950-40-0 | wire_bytes | 66000 | 66000 | bytes | match |
| replication-packed-950-40-1 | p50_ns | 641300 | 201400 | ns | match |
| replication-packed-950-40-1 | p95_ns | 890800 | 249300 | ns | match |
| replication-packed-950-40-1 | p99_ns | 1120700 | 276900 | ns | match |
| replication-packed-950-40-1 | max_ns | 1130700 | 455700 | ns | match |
| replication-packed-950-40-1 | wall_ns | 148867900 | 96165500 | ns | match |
| replication-packed-950-40-1 | cpu_ns | 140625000 | 93750000 | ns | match |
| replication-packed-950-40-1 | peak_rss_bytes | 8802304 | 8871936 | bytes | match |
| replication-packed-950-40-1 | messages | 40000 | 40000 | count | match |
| replication-packed-950-40-1 | bytes | 1440000 | 1440000 | bytes | match |
| replication-packed-950-40-1 | batches | 8000 | 8000 | count | match |
| replication-packed-950-40-1 | wire_bytes | 1578000 | 1578000 | bytes | match |
| replication-packed-950-40-10 | p50_ns | 2103200 | 1717500 | ns | match |
| replication-packed-950-40-10 | p95_ns | 3885800 | 2697600 | ns | match |
| replication-packed-950-40-10 | p99_ns | 4926400 | 3144400 | ns | match |
| replication-packed-950-40-10 | max_ns | 5970600 | 3299200 | ns | match |
| replication-packed-950-40-10 | wall_ns | 389184300 | 461170200 | ns | match |
| replication-packed-950-40-10 | cpu_ns | 328125000 | 250000000 | ns | match |
| replication-packed-950-40-10 | peak_rss_bytes | 8806400 | 8794112 | bytes | match |
| replication-packed-950-40-10 | messages | 380000 | 380000 | count | match |
| replication-packed-950-40-10 | bytes | 13680000 | 13680000 | bytes | match |
| replication-packed-950-40-10 | batches | 8000 | 8000 | count | match |
| replication-packed-950-40-10 | wire_bytes | 14158000 | 14158000 | bytes | match |
| replication-packed-950-40-100 | p50_ns | 13628100 | 14169100 | ns | match |
| replication-packed-950-40-100 | p95_ns | 18496000 | 18033100 | ns | match |
| replication-packed-950-40-100 | p99_ns | 23425600 | 20133200 | ns | match |
| replication-packed-950-40-100 | max_ns | 26205900 | 22703500 | ns | match |
| replication-packed-950-40-100 | wall_ns | 1784528100 | 1869821800 | ns | match |
| replication-packed-950-40-100 | cpu_ns | 1781250000 | 1843750000 | ns | match |
| replication-packed-950-40-100 | peak_rss_bytes | 8863744 | 8810496 | bytes | match |
| replication-packed-950-40-100 | messages | 3800000 | 3800000 | count | match |
| replication-packed-950-40-100 | bytes | 136800000 | 136800000 | bytes | match |
| replication-packed-950-40-100 | batches | 8000 | 8000 | count | match |
| replication-packed-950-40-100 | wire_bytes | 140698000 | 140698000 | bytes | match |
| replication-packed-950-40-50 | p50_ns | 7377100 | 7328200 | ns | match |
| replication-packed-950-40-50 | p95_ns | 8802800 | 8907500 | ns | match |
| replication-packed-950-40-50 | p99_ns | 9842500 | 9820000 | ns | match |
| replication-packed-950-40-50 | max_ns | 11094900 | 10847700 | ns | match |
| replication-packed-950-40-50 | wall_ns | 995940100 | 983613500 | ns | match |
| replication-packed-950-40-50 | cpu_ns | 968750000 | 953125000 | ns | match |
| replication-packed-950-40-50 | peak_rss_bytes | 8867840 | 8867840 | bytes | match |
| replication-packed-950-40-50 | messages | 1900000 | 1900000 | count | match |
| replication-packed-950-40-50 | bytes | 68400000 | 68400000 | bytes | match |
| replication-packed-950-40-50 | batches | 8000 | 8000 | count | match |
| replication-packed-950-40-50 | wire_bytes | 70398000 | 70398000 | bytes | match |
| replication-packed-950-50-10 | p50_ns | 2201800 | 1726200 | ns | match |
| replication-packed-950-50-10 | p95_ns | 2525300 | 1955300 | ns | match |
| replication-packed-950-50-10 | p99_ns | 4089400 | 2036300 | ns | match |
| replication-packed-950-50-10 | max_ns | 4114000 | 2464100 | ns | match |
| replication-packed-950-50-10 | wall_ns | 347386700 | 293835000 | ns | match |
| replication-packed-950-50-10 | cpu_ns | 343750000 | 281250000 | ns | match |
| replication-packed-950-50-10 | peak_rss_bytes | 9691136 | 9728000 | bytes | match |
| replication-packed-950-50-10 | messages | 475000 | 475000 | count | match |
| replication-packed-950-50-10 | bytes | 17100000 | 17100000 | bytes | match |
| replication-packed-950-50-10 | batches | 10000 | 10000 | count | match |
| replication-packed-950-50-10 | wire_bytes | 17697500 | 17697500 | bytes | match |
| replication-packed-churn | p50_ns | 2134700 | 1624200 | ns | match |
| replication-packed-churn | p95_ns | 3161400 | 2851200 | ns | match |
| replication-packed-churn | p99_ns | 3801400 | 3156100 | ns | match |
| replication-packed-churn | max_ns | 4198400 | 3228400 | ns | match |
| replication-packed-churn | wall_ns | 423651100 | 389239300 | ns | match |
| replication-packed-churn | cpu_ns | 421875000 | 359375000 | ns | match |
| replication-packed-churn | peak_rss_bytes | 8699904 | 8716288 | bytes | match |
| replication-packed-churn | messages | 380000 | 380000 | count | match |
| replication-packed-churn | bytes | 13680000 | 13680000 | bytes | match |
| replication-packed-churn | batches | 8000 | 8000 | count | match |
| replication-packed-churn | wire_bytes | 17438000 | 17438000 | bytes | match |
| replication-packed-visibility | p50_ns | 972400 | 767700 | ns | match |
| replication-packed-visibility | p95_ns | 1109300 | 1193600 | ns | match |
| replication-packed-visibility | p99_ns | 1330500 | 1353000 | ns | match |
| replication-packed-visibility | max_ns | 1415100 | 1471200 | ns | match |
| replication-packed-visibility | wall_ns | 169011200 | 138067700 | ns | match |
| replication-packed-visibility | cpu_ns | 156250000 | 140625000 | ns | match |
| replication-packed-visibility | peak_rss_bytes | 6914048 | 6938624 | bytes | match |
| replication-packed-visibility | messages | 190000 | 190000 | count | match |
| replication-packed-visibility | bytes | 6840000 | 6840000 | bytes | match |
| replication-packed-visibility | batches | 8000 | 8000 | count | match |
| replication-packed-visibility | wire_bytes | 7128000 | 7128000 | bytes | match |
| session-10-0-session-physics0 | p50_ns | 90500 | 90500 | ns | match |
| session-10-0-session-physics0 | p95_ns | 128000 | 90500 | ns | match |
| session-10-0-session-physics0 | p99_ns | 242100 | 128000 | ns | match |
| session-10-0-session-physics0 | max_ns | 259500 | 167800 | ns | match |
| session-10-0-session-physics0 | wall_ns | 148856000 | 138264400 | ns | match |
| session-10-0-session-physics0 | cpu_ns | 140625000 | 125000000 | ns | match |
| session-10-0-session-physics0 | peak_rss_bytes | 29872128 | 30072832 | bytes | match |
| session-10-0-session-physics0 | batched_bytes | 426480 | 426480 | bytes | match |
| session-20-0-doors-physics0 | p50_ns | 181000 | 128000 | ns | match |
| session-20-0-doors-physics0 | p95_ns | 362000 | 181000 | ns | match |
| session-20-0-doors-physics0 | p99_ns | 434200 | 256000 | ns | match |
| session-20-0-doors-physics0 | max_ns | 434200 | 318000 | ns | match |
| session-20-0-doors-physics0 | wall_ns | 200722000 | 158499900 | ns | match |
| session-20-0-doors-physics0 | cpu_ns | 203125000 | 140625000 | ns | match |
| session-20-0-doors-physics0 | peak_rss_bytes | 29966336 | 30179328 | bytes | match |
| session-20-0-doors-physics0 | batched_bytes | 426960 | 426960 | bytes | match |
| session-20-0-session-physics0 | p50_ns | 181000 | 128000 | ns | match |
| session-20-0-session-physics0 | p95_ns | 256000 | 181000 | ns | match |
| session-20-0-session-physics0 | p99_ns | 362000 | 235100 | ns | match |
| session-20-0-session-physics0 | max_ns | 406300 | 281600 | ns | match |
| session-20-0-session-physics0 | wall_ns | 190766400 | 158770600 | ns | match |
| session-20-0-session-physics0 | cpu_ns | 171875000 | 156250000 | ns | match |
| session-20-0-session-physics0 | peak_rss_bytes | 29913088 | 29974528 | bytes | match |
| session-20-0-session-physics0 | batched_bytes | 1638960 | 1638960 | bytes | match |
| session-20-0-session-physics1 | p50_ns | 512000 | 512000 | ns | DIFFER |
| session-20-0-session-physics1 | p95_ns | 724000 | 724000 | ns | DIFFER |
| session-20-0-session-physics1 | p99_ns | 1022100 | 948200 | ns | DIFFER |
| session-20-0-session-physics1 | max_ns | 1022100 | 1015300 | ns | DIFFER |
| session-20-0-session-physics1 | wall_ns | 735926100 | 713833300 | ns | DIFFER |
| session-20-0-session-physics1 | cpu_ns | 734375000 | 703125000 | ns | DIFFER |
| session-20-0-session-physics1 | peak_rss_bytes | 147533824 | 147619840 | bytes | DIFFER |
| session-20-0-session-physics1 | batched_bytes | 1552701 | 1554446 | bytes | DIFFER |
| session-20-1000-session-physics0 | p50_ns | 362000 | 256000 | ns | match |
| session-20-1000-session-physics0 | p95_ns | 1024000 | 362000 | ns | match |
| session-20-1000-session-physics0 | p99_ns | 1024000 | 512000 | ns | match |
| session-20-1000-session-physics0 | max_ns | 3154700 | 2435800 | ns | match |
| session-20-1000-session-physics0 | wall_ns | 411439200 | 231943300 | ns | match |
| session-20-1000-session-physics0 | cpu_ns | 375000000 | 218750000 | ns | match |
| session-20-1000-session-physics0 | peak_rss_bytes | 30330880 | 30502912 | bytes | match |
| session-20-1000-session-physics0 | batched_bytes | 1860780 | 1860780 | bytes | match |
| session-20-500-session-physics0 | p50_ns | 256000 | 181000 | ns | match |
| session-20-500-session-physics0 | p95_ns | 362000 | 256000 | ns | match |
| session-20-500-session-physics0 | p99_ns | 512000 | 362000 | ns | match |
| session-20-500-session-physics0 | max_ns | 1461700 | 1468700 | ns | match |
| session-20-500-session-physics0 | wall_ns | 264785500 | 180985100 | ns | match |
| session-20-500-session-physics0 | cpu_ns | 265625000 | 171875000 | ns | match |
| session-20-500-session-physics0 | peak_rss_bytes | 29958144 | 30126080 | bytes | match |
| session-20-500-session-physics0 | batched_bytes | 1750160 | 1750160 | bytes | match |
| session-40-0-session-physics0 | p50_ns | 362000 | 256000 | ns | match |
| session-40-0-session-physics0 | p95_ns | 512000 | 362000 | ns | match |
| session-40-0-session-physics0 | p99_ns | 724000 | 507400 | ns | match |
| session-40-0-session-physics0 | max_ns | 850300 | 507400 | ns | match |
| session-40-0-session-physics0 | wall_ns | 304208200 | 212524500 | ns | match |
| session-40-0-session-physics0 | cpu_ns | 281250000 | 218750000 | ns | match |
| session-40-0-session-physics0 | peak_rss_bytes | 29925376 | 30003200 | bytes | match |
| session-40-0-session-physics0 | batched_bytes | 6397920 | 6397920 | bytes | match |
| slforge-prototype-ffi | wall_ns | 95825300 | 95301400 | ns | not available |
| slforge-prototype-ffi | cpu_ns | 93750000 | 78125000 | ns | not available |
| slforge-prototype-ffi | peak_rss_bytes | 22122496 | 22122496 | bytes | not available |
| slforge-prototype-ffi | ffi_c_c_identity_managed_allocated_bytes | 0 | 0 | bytes | not available |
| slforge-prototype-ffi | ffi_c_c_identity_ns_per_call | 1.19 | 1.23 | ns | not available |
| slforge-prototype-ffi | ffi_c_rust_atomic_callback_managed_allocated_bytes | 0 | 0 | bytes | not available |
| slforge-prototype-ffi | ffi_c_rust_atomic_callback_ns_per_call | 9.47 | 9.41 | ns | not available |
| slforge-prototype-ffi | ffi_rust_c_identity_ns_per_call | 3.91 | 3.91 | ns | not available |
| slforge-prototype-ffi | ffi_rust_c_rust_probe_ns_per_call | 14.48 | 14.50 | ns | not available |
| slforge-prototype-ffi | ffi_rust_rust_identity_ns_per_call | 0.87 | 0.90 | ns | not available |
| state-active | mean_ns | 84950 | 38322 | ns | match |
| state-active | wall_ns | 43908500 | 23095600 | ns | match |
| state-active | cpu_ns | 31250000 | 15625000 | ns | match |
| state-active | peak_rss_bytes | 5529600 | 5578752 | bytes | match |
| state-active | allocations | 182406 | 3334 | count | match |
| state-active | allocated_bytes | 1599608 | 1050268 | bytes | match |
| state-idle | mean_ns | 85187 | 41196 | ns | match |
| state-idle | wall_ns | 43890100 | 23336900 | ns | match |
| state-idle | cpu_ns | 46875000 | 31250000 | ns | match |
| state-idle | peak_rss_bytes | 5533696 | 5570560 | bytes | match |
| state-idle | allocations | 180700 | 1100 | count | match |
| state-idle | allocated_bytes | 1560600 | 963000 | bytes | match |
| udp-loopback-burst | p50_ns | 334100 | 320900 | ns | match |
| udp-loopback-burst | p95_ns | 444800 | 398800 | ns | match |
| udp-loopback-burst | p99_ns | 523700 | 457500 | ns | match |
| udp-loopback-burst | max_ns | 592900 | 515500 | ns | match |
| udp-loopback-burst | wall_ns | 168407900 | 157773100 | ns | match |
| udp-loopback-burst | cpu_ns | 156250000 | 156250000 | ns | match |
| udp-loopback-burst | peak_rss_bytes | 5197824 | 5206016 | bytes | match |
| udp-loopback-burst | messages | 6400 | 6400 | count | match |
| udp-loopback-burst | bytes | 6400 | 6400 | bytes | match |
