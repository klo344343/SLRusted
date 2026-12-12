# Changelog

## 0.1.0-alpha.5 — не опубликована (15.0, ветка миграции)

- Полный перенос на SCP:SL 15.0: данные, версии, wire-форматы, интероп с оригинальными библиотеками 15.0 на loopback.
- SCP-953: slash, fox hunt, pounce, bewitch, grapple с решениями kill/disguise, essence-экономика, полиморфные маскировки.
- Surface 15.0: ArtPass, Christmas-вариант с blast-gates и chopper, новые лифты (кривые движения кабин, Gate A внутренние двери), SZ-двери.
- Общий путь `RoleSpawnFlags` для всех ролей, включая новый бит `ShowIntroScreen` и RA `forcerole` с байтом флагов; сохранение yaw/pitch без `UseSpawnpoint`.
- DrivableChaosCar: серверный релей кадров и position override.
- Физика: сон тел внутри waypoint лифта, sweep капсулы при стартовом перекрытии, анимация внутренних дверей Gate A (AnimatorOverrideController в экстракторе).
- Экстрактор: SerializeReference typetree fallback (сценарии вархеда и данные SCP-953 снова извлекаются).

Ограничения: клиентская приёмка 15.0 ещё не выполнена — см. `CLIENT_QA_REQUIRED.md`; Alpha 4 (14.2.9) и `alpha3-pre` не изменены. Детали: `docs/alpha5-release-notes.md`.

## 0.1.0-alpha.3 — 2026-12-05 (Pre-release)

- Correct SCP-127 locker greeting order, first draw and regenerated ammunition handling.
- Match shotgun reload and pump event timing, including the extracted load-two exit transition.
- Restore firing after an empty Logicer reload and an interrupted shotgun reload.
- Correct grounded capsule skin width and use measured LCZ door animation curves.
- Avoid stale movement velocity on stationary ragdolls.
- Record owner acceptance and the remaining collider, object physics and client QA limitations.
- Ship Windows and Linux x86_64 packages at `alpha3-pre` (`7e1afb4`).

Validation: the owner accepted movement, SCP-127, Logicer and the tested automatic weapons on earlier candidate builds; the last shotgun transition is pending client retest. Linux private fixture preflight is pending. See [Alpha 3 validation](docs/alpha3-validation.md) and [known issues](docs/alpha-known-issues.md).

## 0.1.0-alpha.2

- Bootstrap dedicated-server configuration on Windows, Linux and portable installs.
- Keep explicit TOML settings independent of neighboring vanilla settings and preserve BOM handling on reload.
- Initialize shared and per-port SLForge scopes and order managed plugins by their declared dependencies.
- Let managed plugins create default settings while preserving operator edits.

## 0.1.0-alpha.1

- Initial release candidate for the independent SCP: Secret Laboratory 14.2.9 server.
- Integrate gameplay, physics and security changes from the final parity branch.
- Add build version reporting and graceful Linux signal handling.
- Add native Windows and Linux packages with a loopback-only launch profile.
- Record remaining parity differences and the original-client acceptance checklist.
