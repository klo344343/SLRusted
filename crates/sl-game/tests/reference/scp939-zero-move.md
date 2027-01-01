# Synthetic grounded zero-move reference

Clean Unity 6000.4.11f1, no game assets or targets. `Cct939ZeroMoveParity.cs` uses the admitted PB2 controller dimensions (height 1.875, radius .36, skin .06, step .22, slope45, center zero); tests both minMoveDistance .001 (native preset default) and zero, so the exact zero-movement witness does not rely on an unexported prefab override. It compares normal grounded stick movement with the native suppressed-jump yVelocity=0 case at 60/190Hz, stationary and small ordinary horizontal speeds; the next frame tests base half-gravity and the stock full-focus/non-lunging downward clamp.

Native clean run exit 0, `Cct939ZeroMoveParity PASS`, CSV SHA256 `6A97CB32B233038D597EF90F420754BD2F291A58046F1484F97A523C85A132AB` (48 rows).

- 24/24 normal negative-stick cases remain grounded.
- 8/8 stationary zero moves clear grounded, including both minMoveDistance values/rates. 16/16 nonzero horizontal cases remain grounded even with zero vertical movement.
- Next full-focus downward-clamp restores grounding in all four stationary cases; base half-step restores grounding in three, and one 190Hz/.001 case remains ungrounded due very small displacement. This demonstrates the value of the exact native downward clamp, not a reason to synthesize ground contact.

Rust test uses admitted PB2 role/template data and a synthetic floor, through the ordinary in-memory Session focus and movement entry points. It verifies turning 90 degrees without Space does not cancel focus; blocked stationary Space briefly clears grounded without displacement; a negative focus-target RPC arrives; C remains continuously held and refocuses; a subsequent ordinary valid jump works. No combat targeting, no user/game data in this fixture.

```powershell
$env:SLRUSTED_TEST_DATA = $AdmittedPB2Data
cargo test --locked --offline --jobs 2 -p sl-game --test scp939_zero_move -- --ignored --nocapture
```

The Rust regression is source-only, NOT RUN at preparation time. Native evidence is proven; runtime original-client acceptance still requires user QA.
