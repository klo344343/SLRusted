# Round 2 client QA

The owner runs these scenarios with the official 14.2.9 client. Record the server commit,
configuration, seed, client build, reproducer inputs and relevant counters for every run.

1. Run the default configuration. Verify two clients can join, enter a round, reconnect and
   join during an active round. Compare spawn, visibility, ownership, RPC, state and destroy order.
2. Repeat with `[runtime]` `mode = "fixed"` and then `"bounded_hybrid"`. Observe the runtime
   counters and confirm activity during qualifying work. Restart during load, disconnect and
   reconnect a player, and verify the next scene does not apply old state.
3. Check SCP-1853 against visible and occluded threats. Use doors and lifts while the effect is
   active, and compare effect intensities, audio and timing with the default path.
4. Load the SLForge fixture and exercise its synchronous damage callback, unload/reload and
   shutdown. Check that game access is limited to the intended console command phase.
5. In an offline test world, baseline the 520 SCP-018 case against the roughly 800 Micro-HID
   case. Record server frame histograms, process working set, reliable backlog and disconnect
   reason, as well as client frame time during object creation. A transport ACK or RTT sample
   provides no client frame-time measurement.
6. Verify reliable pressure handling with a slow legitimate connection while another client
   remains active. Report any unexplained loss, waiting or disconnect once limits are reached.

Adaptive Spawn Budget profiles and varied physics rates are pending. The cases above test
current immediate spawn publication and stable physics.
