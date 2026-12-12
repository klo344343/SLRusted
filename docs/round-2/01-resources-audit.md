# Round 2 — Agent 01: глубокий аудит Resource Architecture

**Дата:** 2026-11-29\
**Ветка:** `arch/round2-01-resources`\
**База:** `8543b9b3852277b30321ed0a0b20803c8413e80c`\
**Начальный HEAD аудита:** `756c8c0eeb560b1e387b58bb44ffdfdc8fcbe7c4`\
**Агент 02 (read-only):** `D:\SLRusted-round2\02-dependencies`, commit `eb570f0`\
**Итоговый статус:** **NOT_READY_FOR_INTEGRATION**

---

## 1. Вердикт

Реализация от `dcc2d8d` сохраняет игровую и сетевую семантику базового коммита и действительно
убирает дублирование **35 физических полей** `Session`. Но это **ещё не многопоточная
архитектура**:

- девять `ResourceGroup` — это логическая группировка и borrow-only проекции;
- `SessionViews` покрывает только **27 прямых полей** `Session` (по три на группу);
- из **173 прямых полей** `Session` после аудита только 6 являются владельцами-структурами (`network`,
  `lifecycle`, `world_id`, `runtime`, `player_meta`, `shields`); остальные по-прежнему живут в
  самом `Session`;
- почти все игровые операции требуют `&mut Session` плюс внешние `World`, `MirrorServer`,
  `Players`; передать независимый ресурс в систему без `Session` сегодня можно только для
  PreparedWork-контракта и нескольких чистых структур;
- production-путь остаётся последовательным; собственный runtime/worker pool не добавлен.

Поэтому статус **NOT_READY_FOR_INTEGRATION** не может быть изменён до появления реальных
system-level borrow-контрактов и планировщика, использующего граф агента 02.

### Найденные дефекты и исправления

| ID | Серьёзность | Дефект | Доказательство | Исправление | Регрессионный тест |
|---|---|---|---|---|---|
| D1 | **Critical** | Все lifecycle-хуки игрового цикла были обёрнуты в `debug_assert!(record(...))`. В release выражение не вычисляется: ledger пуст, `generation` всегда 0. | `session.rs:648-652`, `2538`, `3789`, `4525`, `4538`, `5217` в `756c8c0` | Хуки стали безусловными `record(...)`; `SessionCreated` записывается в конструкторе; `RoundRestarted` заменён на `RoundRestartRequested` в точке запроса. | `lifecycle_hooks_are_recorded_without_debug_assertions` |
| D2 | **High** | `note_shutdown()` существовал, но production его не вызывал ни в одном из трёх shutdown-путей. | `crates/slrusted/src/main.rs`: возвраты `Ok(())` без вызова | Вызов добавлен во все три точки остановки и в error-пути перестройки мира. | `shutdown_marks_a_new_generation`; проверка вызова в `main.rs` вручную |
| D3 | **Critical** | Fast restart создаёт новый `Session`; `generation` обнулялся, stale work из старого раунда мог пройти проверку. | `Session::new()` в `756c8c0` | Добавлен process-wide `world_id: u64`; `carry_resource_lifecycle()` переносит generation/plan_revision, но не `world_id`; после успешной сборки вызывается `note_round_restarted()`. | `fast_restart_keeps_epochs_but_changes_world_identity` |
| D4 | **Critical** | `PreparedWork<T>` имел только `generation: u32` и публичные поля. Не различались мир, раунд, план, игрок, объект и версия входа; результат можно было подменить. | `resources.rs:679-700` в `756c8c0` | Введена `WorkEpoch` из 6 компонентов; поля `PreparedWork` приватны; `Session::work_epoch()` и `Session::accept_work()`; `accept_work()` дополнительно сверяет world/generation/plan с самим `Session`, а не только с переданным `current`. | `stale_work_is_rejected_on_every_epoch_component`, `fast_restart_keeps_epochs_but_changes_world_identity`, `reconnect_changes_player_epoch_and_rejects_prepared_work` |
| D5 | **High** | `BoundedWorkQueue<T>` ограничивал только число элементов; один элемент с большим `Vec` обходил лимит памяти. | `resources.rs:707-755` в `756c8c0` | Добавлены `byte_budget`, учёт `bytes`, `size` в `PreparedWork`, `QueueError::ByteBudget`, `clear()`, `retain_valid()`. | `work_queue_enforces_byte_budget_and_refills_after_clear`, `work_queue_zero_capacity_rejects_everything`, `stale_work_is_rejected_on_every_epoch_component` |
| D6 | **High** | `SessionViews` выдавал `&mut NetworkIds` и `&mut ResourceLifecycle`, позволяя переписать immutable id и вложить `record()` в обход контракта. | `resources.rs:667-677` в `756c8c0` | `ids: &NetworkIds`, `lifecycle: &ResourceLifecycle`. Добавлены compile-fail doc tests на оба случая и на дублирование view. | `cargo test -p sl-game --doc`: 3 compile-fail теста PASS |
| D7 | **Medium** | Disconnect оставлял `motor_trace_last`, `scp018_damaged`, `pending_scp049_actions`, `scp079_pending_signal_loss`. `ConnectionId` переиспользуется free-list'ом `litenet`, поэтому старые записи могли приписаться новому игроку. | `session.rs:3788-3915` | Точечная очистка в `on_disconnected()` без изменения сетевых команд. | `disconnect_clears_every_per_connection_pending_table` |
| D8 | **Medium** | `RESOURCE_DECLARATIONS` не содержали `SessionCreated` ни в одном `invalidated_by`; `RoleChanged` не инвалидировал Physics/Facility/Network/Runtime. | `resources.rs:159-244` в `756c8c0` | Таблицы расширены; добавлен `RoundRestartRequested`; все события имеют непустую группу инвалидации. | `every_group_has_one_declaration_and_valid_sets` |
| D9 | **High** | `accept_work()` в исходной реализации принимал `current`, переданный вызывающим; stale результат можно было «оправдать» stale-штампом. | текущий аудит | Session-side проверка `world_id`, `generation`, `plan_revision`. | `fast_restart_keeps_epochs_but_changes_world_identity` |
| D10 | **Architectural** | Разделение остаётся декларативным: `ResourceDeclaration` не потребляется planning-кодом; широкие `&mut`-проекции не дают system-level гарантий. | поиск по репозиторию: потребителей нет вне тестов | Не исправлено в этом change: требуется отдельный проход с агентами 02/08. Отчёт фиксирует ограничение. | изолированный `resource_parallelism.rs` показывает, что примитивы пригодны, но не подключает их к production |

---

## 2. Что реально разделено

### 35 вынесенных полей

| Владелец | Поля | Тип владения | Может ли измениться через `SessionViews` |
|---|---|---|---|
| `NetworkIds` | 19 message id (role sync/pack, stat, reserve ammo, preferences, FPC position/from-client, damage indicator, autosync, attachment code/pack/preference, subroutine, hitmarker, position/rotation override, spectatable visibility, gravity, scale) | immutable, создаётся один раз в `Session::new()` | **Нет**, только `&NetworkIds` |
| `RuntimeScratch` | `position_entries`, `position_writer`, `position_packet`, `firearm_context_scratch`, `effect_ticks_scratch`, `physics_updates`, `send_rate`, `send_cooldown` | буферы owner-потока; `reset_for_tick()` сохраняет ёмкости | Да, через `&mut RuntimeScratch` |
| `PlayerIdentityResources` | `display_names`, `custom_infos`, `vc_privacy`, `player_identities`, `retired_identities`, `death_screens` + новые `incarnation`, `next_incarnation`, `retired_incarnations` | disconnect-lifecycle, retired identity bounded to 4096 | Да, через `&mut PlayerIdentityResources` |
| `ShieldResources` | `scp_shield_regen_at`, `scp_shield_sent_max` | приватные тайминги щита | Да, через `&mut ShieldResources` |

`ResourceLifecycle` и `world_id` — новые владельцы метаданных lifecycle, а не игровых данных.

### Девять проекций `SessionViews`

| Группа | Проекция (3 прямых поля) | Реальный authoritative owner |
|---|---|---|
| Player | `roles`, `health`, `identity` | `Session` / `PlayerIdentityResources` |
| Inventory | `inventories`, `searches`, `medicines` | `Session` |
| Physics | `physics`, `waypoints`, `pending_door_ops` | `Session` |
| Scp | `scp173`, `scp079`, `grenades` | `Session` |
| Facility | `facility`, `elevators`, `rooms` | `Session` |
| Round | `round`, `waves`, `cassie` | `Session` |
| Effect | `effects`, `hume_shield`, `shields` | `Session` / `ShieldResources` |
| Network | `ids`, `sent`, `reserve_last_sent` | `NetworkIds` + `Session` |
| Runtime | `scratch`, `simulation_now`, `lifecycle` | `RuntimeScratch` + `ResourceLifecycle` |

Ключевой момент: проекции не копируют состояние и не пересекаются — за счёт деструктуризации
`let Self { ... } = self` в `Session::resources_mut()`. Но они дают доступ **ко всей группе**, а не к
конкретной системе. Это не system-level ownership.

---

## 3. Карта оставшихся полей `Session`

Всего прямых полей: **173**. Ниже — классификация по логическим группам. **Фактический владелец
всех перечисленных полей — сам `Session`**; логическая группа не превращает их в независимые
владельцы и не позволяет передать их в систему без `&mut Session`.

| Группа | Число | Поля |
|---|---:|---|
| Player | 42 | `previous_wave`, `scp_damage_steps`, `roles`, `dummy_followers`, `dummy_keys`, `dummy_key_registrations`, `dummy_role_keys`, `dummy_role_key_registrations`, `role_started_at`, `role_trace`, `active_wave`, `trace_note`, `order`, `pending_pack`, `started_at`, `reserve_last_sent`, `preferences`, `scps_overflowing`, `pending_stats`, `fpc`, `motors`, `motor_trace_last`, `gravities`, `sent`, `sss`, `sss_permission_cache`, `friendly_fire`, `friendly_fire_triggers`, `voice`, `history`, `locomotion_poses`, `hitbox_motion`, `x_screen_edges`, `nicknames`, `player_meta`, `scales`, `admin_flags`, `mute_flags`, `noclip_permitted`, `gameplay_data`, `health`, `pending_firearm_sync` |
| Inventory | 8 | `inventories`, `searches`, `admin_toys`, `candy`, `cold`, `generators`, `medicines`, `cola` |
| Physics / Facility | 34 | `facility`, `windows`, `teslas`, `scp914`, `scp914_recipes`, `pocket_dimension`, `intercom`, `workstations`, `deadman`, `drawable_lines`, `waypoints`, `visualized_colliders`, `seasonal_objects`, `seasonal`, `pinata_doors`, `physics`, `chopper`, `door_states`, `locker_states`, `chamber_states`, `pending_door_ops`, `door_targets`, `elevators`, `lockers`, `decontamination`, `decontamination_events`, `decontamination_check`, `warhead`, `warhead_panels`, `warhead_events`, `rooms`, `connector_poses`, `timed_173_done`, `lockdown_unlock` |
| SCP | 59 | `scp_shield_overflow_bonus`, `grenades`, `scp018_damaged`, `scp173_params`, `scp173`, `scp049_params`, `scp049`, `scp0492_params`, `scp0492`, `scp096_params`, `scp096`, `scp096_shield_blocked`, `scp106_params`, `scp106`, `corroding_attacker`, `scp1509_save_at`, `scp939_params`, `scp939`, `scp939_cloud_template`, `scp939_cloud_ids`, `tantrum_template`, `tantrums`, `prismatic_cloud_template`, `prismatic_clouds`, `sugar_high`, `resurrections`, `cardiac_attacker`, `zombie_health`, `scp079_params`, `scp079_cameras`, `scp079`, `scp079_recontainer`, `scp079_last_block`, `scp079_protection_cooldown`, `scp079_teammates`, `scp079_hid_available`, `scp079_hid_damage_cooldown`, `scp079_door_snapshot`, `scp079_door_info`, `scp079_door_forward`, `scp079_door_interactable`, `scp079_player_ids`, `scp079_net_ids`, `scp079_pending_signal_loss`, `scp3114_params`, `scp3114`, `scp1507_params`, `scp1507`, `flamingo_spawner`, `flamingo_revival`, `scp3114_initial_ragdolls_done`, `scp3114_history`, `pending_actions`, `pending_scp049_actions`, `pending_scp3114_actions`, `pending_scp3114_ragdoll_removals`, `scp1344_synced`, `scp1344`, `scp1853` |
| Round | 10 | `round`, `assigner`, `spawnpoints`, `round_start`, `summary`, `restart_requested`, `waves`, `unit_names`, `cassie`, `dummy_spawned_this_round` |
| Effect | 5 | `effects`, `hume_shield`, `shields`, `scp1576`, `scp268` |
| Network | 3 | `network`, `config_synchronizer`, `schema` |
| Runtime | 5 | `lifecycle`, `world_id`, `runtime`, `last_update`, `simulation_now` |
| Session-wide | 7 | `config`, `fog_layout`, `spectating`, `disarming`, `ragdolls`, `ragdolls_alive`, `ragdoll_records` |

Сумма: 42 + 8 + 34 + 59 + 10 + 5 + 3 + 5 + 7 = **173** уникальных поля; дублирования в таблице нет.

**Вывод:** механический перенос ещё 100+ полей ради уменьшения `Session` не решит проблему —
нужны узкие контракты на уровне систем и реальные borrow'ы, а не новые контейнеры.

---

## 4. Lifecycle: пути и их состояние

| Событие | Где записывается | Состояние после аудита |
|---|---|---|
| SessionCreated | `Session::new()` | безусловно, count=1 |
| Player connect / reconnect | `on_player_added()`, `set_player_identity()` | `player_meta.touch()` создаёт новую incarnation |
| RoleChanged | `change_role_inner()` | безусловно + `player_meta.touch()` |
| PlayerDisconnected | `on_disconnected()` | безусловно + очистка 4 дополнительных таблиц |
| ObjectDestroyed | `destroy_admin_toy()` | безусловно |
| RoundEnded | `round_end` advance | безусловно |
| RoundRestartRequested | `round_end::Action::Restart` | безусловно; инвалидирует план, но не generation |
| RoundRestarted | `main.rs` после успешного `build_round()` | безусловно; generation +1 |
| Shutdown | три возврата в `main.rs` + error-пути rebuild | безусловно |
| Failed world rebuild | `assets.ensure`/`build_round` error | `session.note_shutdown()` до `return Err` |
| Item create/destroy | нет отдельного события | `ObjectDestroyed` только для admin toy; остальные объекты отслеживаются через net id в `WorkEpoch` |

Ledger ограничен 64 записями, счётчики `u64` с `saturating_add`, вложенные переходы отклоняются.
`plan_revision` меняется на каждом завершённом событии, `generation` — только на успешном
рестарте/остановке. Три разных счётчика не смешиваются:

- `ResourceLifecycle::generation()` — epoch игрового раунда;
- `ResourceLifecycle::plan_revision()` — invalidation cached plans;
- `GraphCache::generation()` / `DependencyGraph::id()` — ownership агента 02, в `Session` не хранятся.

---

## 5. PreparedWork и очередь

### Granularity актуальности

Одного global generation недостаточно. `WorkEpoch` содержит:

| Компонент | Что инвалидирует |
|---|---|
| `world_id` | новый `Session` / перестроенная сцена |
| `generation` | успешный рестарт раунда или shutdown |
| `plan_revision` | любое lifecycle-событие, включая запрос рестарта и смену роли |
| `player_epoch` | reconnect/смена identity/роль одного `ConnectionId` |
| `object_epoch` | подмена net id (например, тот же id у другого объекта) |
| `input_epoch` | версия input snapshot, которой пользуется система |

`Session::accept_work()` дополнительно проверяет session-owned компоненты, поэтому stale-штамп
нельзя подсунуть как «текущий». Повторное применение невозможно: `drain_in_order()` consuming
итератор, `retain_valid()` удаляет устаревшие записи. Частичная ошибка вычисления не портит
состояние: результат просто не принимается и считается rejected.

### BoundedWorkQueue

- лимит по числу элементов **и** по байтам (`byte_budget`, `bytes`, `size`);
- `capacity == 0` — корректный permanently-full queue;
- `QueueError::Full` / `ByteBudget` / `InvalidSize` не молча роняют обязательные операции —
  вызывающий обязан обработать отказ (backpressure), очередь не переупорядочивает элементы;
- `clear()` используется для shutdown/failed rebuild;
- `retain_valid()` оставляет только актуальные результаты и возвращает число отклонённых;
- очередь **не является worker pool** и не дублирует агента 03: только owner-thread hand-off.

---

## 6. Семантика относительно `8543b9b`

Проверено read-only сравнением `git diff 8543b9b..756c8c0` и повторным чтением изменённых путей:

- wire-протокол, message id, порядок сетевых отправок и игровых обновлений не изменены;
- генерация net id, player identity, Hume Shield/AHP и clamp `1 / clamp(tickrate, 10, 60)`
  сохранены;
- retired identity остаётся bounded to 4096;
- зависимости round 1.5 (lazy waypoint lookup, dirty tracking, profiler scopes) не тронуты;
- lifecycle-ledger и disconnect-cleanup добавлены как диагностика/исправление stale-state и не
  отправляют новых сообщений.

Единственное намеренное поведенческое изменение — очистка четырёх stale-таблиц при disconnect
(D7). Это исправление ранее существующей утечки/переиспользования состояния, а не изменение игровых правил.
Клиентская приёмка не проводилась (клиент запускать запрещено).

---

## 7. Проверка реального параллелизма

Изолированные примеры: `crates/sl-game/tests/resource_parallelism.rs`.

Доказано:

- `PreparedWork<Vec<i64>>: Send` (compile-time assertion);
- общий immutable input (`Arc<Vec<i64>>`) читается двумя потоками одновременно;
- два независимых mutable output (`Vec`, `HashMap`) модифицируются параллельно через scoped borrows;
- epoch захватывается на owner thread до отправки работы;
- вычисление идёт в потоках, commit выполняется на owner thread в порядке `sequence`, а не в порядке
  завершения потоков;
- stale epoch (`object_epoch` подменён) отклоняется `retain_valid()`;
- повторное применение невозможно из-за consuming drain.

Production-путь **не подключён** к этим примерам. Это доказательство пригодности примитивов, а не
готовый планировщик.

Compile-fail проверки в doc tests (`cargo test -p sl-game --doc`, 3/3 PASS):

1. нельзя дублировать `views.player.identity` в два `&mut`;
2. нельзя получить `&mut NetworkIds` из view;
3. нельзя вызвать `record()` через `views.runtime.lifecycle`.

Benchmark harness: `crates/sl-game/examples/resource_bench.rs` (lifecycle.record, epoch.matches,
queue push/drain). Сравнительные замеры во время активных сборок других агентов не запускались.

---

## 8. Совместимость с агентом 02 (`eb570f0`)

### Единый источник идентификаторов

Агент 01 поставляет стабильные числа и имена; агент 02 владеет алгоритмом графа.

```rust
// adapter в интеграционном слое, НЕ в Session
use sl_dependencies::decl::{ResourceAccess, ResourceDecl};
use sl_dependencies::ids::ResourceId;
use sl_game::resources::{Access, ResourceGroup, RESOURCE_DECLARATIONS};

let id = ResourceId::new(ResourceGroup::Player.id()); // 1..=9, 0 зарезервирован
let decl = ResourceDecl::new(id, ResourceGroup::Player.as_str());
let mode: Access = Access::Write;
let access = match mode {
    Access::Read => ResourceAccess::read(id),
    Access::Write => ResourceAccess::write(id),
};
```

Точная карта: `ResourceGroup::id()` → `ResourceId`; `as_str()` → `ResourceDecl::name`;
`Access::{Read,Write}` → `AccessMode`; `ResourceRequest` → `Vec<ResourceAccess>`. `SystemDecl`
остаётся собственностью интегратора/агента 02; `RESOURCE_DECLARATIONS.reads/writes` — только
консервативная подсказка для аудита систем, а не готовый `SystemDecl`.

### Фазы и их границы

| Фаза | Владелец | Что использует |
|---|---|---|
| prepare | owner thread | `Session::work_epoch()`, `PreparedWork`, `BoundedWorkQueue::push()` |
| execute | worker pool (агент 03) | только prepared payload + `WorkEpoch`; никаких `&mut Session` |
| validate | owner thread | `retain_valid()` + `Session::accept_work()` + `AccessScope`/`OwnerScope` из агента 02 |
| commit | owner thread | `Stage::commit_order()` агента 02, а не FIFO `sequence` очереди |
| invalidate plan | owner thread | lifecycle event → `GraphCache::invalidate()` только при изменении declarations; для изменения данных достаточно `plan_revision` в epoch |

### Ошибки и зависимости

`GraphError` агента 02 описывает только ошибки деклараций и циклов; runtime-ошибки систем он не
передаёт. Интегратор должен самостоятельно пропускать `transitive_dependents()` системы, завершившейся ошибкой, и
не коммитить её частичные результаты. PreparedWork с несовпавшим epoch удаляется, authoritative
состояние остаётся прежним.

### Конфликты интеграции

- Нет path-зависимости на `02-dependencies`: `sl-game` не импортирует `sl-dependencies`.
- Нет второго графа: `ResourceDeclaration` — плоская таблица, не `DependencyGraph`.
- Нельзя смешивать `GraphCache::generation()`, `DependencyGraph::id()`, `ResourceLifecycle::generation()`.
- `OwnerScope::begin()` требует `OwnerToken`, созданный на owner thread; `SessionViews` не должен
  попадать в worker stage. SLForge-события остаются owner-thread и синхронными.

---

## 9. Интеграционный контракт агентов

| Агент | Контракт | Текущий blocking |
|---|---|---|
| 03 Worker Pool | consuming `PreparedWork<T>` + его `WorkEpoch`, результат возвращается в `BoundedWorkQueue`; пул не знает о `Session` | Готово на уровне примитивов; production не подключён |
| 04 Adaptive Scheduler | планирует по `Stage::commit_order()` агента 02; backpressure по `bytes`/`len` | Ждёт реальных `SystemDecl` и метрик rejected results |
| 05 Multi-Rate Runtime | для каждого тика/подсистемы захватывать `work_epoch(..., input_epoch)`; при lifecycle-событии инвалидировать план | Ждёт привязки input epoch к системам |
| 06 Physics Queries | immutable snapshot в prepared payload; `object_epoch` = net id/инстанс коллайдера | simulation change пока требует `&mut Session` |
| 07 Replication | `sent`/`reserve_last_sent` остаются в `Session`; worker может готовить байты, но отправка — owner thread | `NetworkIds` уже immutable и может разделяться |
| 08 Gameplay Systems | должны перейти на узкие borrow-контракты вместо `&mut Session`; все gameplay-изменения должны проходить lifecycle hooks | **Заблокировано**: 138+ полей всё ещё в `Session` |
| 09 Adaptive Physics | использует PreparedWork с `input_epoch`; применяет только после валидации | Зависит от 06 и 04 |
| 10 SLForge | синхронные события и raw `*mut Session` остаются owner-thread; adapter должен проверить `OwnerToken`/`OwnerScope`, не передавать указатель в worker | Game API недоступен из вложенных callback (ограничение Round 1.5) |

### Порядок интеграции

1. Зафиксировать `ResourceGroup::id()`/`as_str()` как источник `ResourceId`/`ResourceDecl`;
   адаптер, создающий `ResourceDecl`/`ResourceAccess`, живёт **вне** `sl-game`.
2. Принить этот аудит (lifecycle, epochs, cleanup) **до** крупных правок `session.rs` от агентов
   08 и 10 — иначе hooks и очистка потеряются при resolve конфликтов.
3. Агент 03 подключает worker pool к `PreparedWork`/`BoundedWorkQueue`, не меняя `sl-game`.
4. Агенты 04/05 подключают граф агента 02 и `work_epoch()`; commit строго по `commit_order()`.
5. Агент 06/07 переводят physics/replication на prepared snapshots.
6. Агент 08 постепенно заменяет `&mut Session` на system-level borrow'ы; только после этого
   статус может быть пересмотрен.
7. Агент 10 адаптирует SLForge callbacks под owner scope; никаких raw pointer в worker'ы.
8. Финальная клиентская приёмка — владелец проекта.

Файловые конфликты: `crates/sl-game/src/session.rs` (агенты 01/08/10), `crates/slrusted/src/main.rs`
(агенты 01/10), `crates/sl-game/src/resources.rs` (агенты 01/03/04/05). Рекомендуется выделить
adapter в отдельный crate интегратора, чтобы не копировать `SystemDecl` в `sl-game`.

---

## 10. Производительность и память

- `NetworkIds` — 19 `u16`, создаются один раз; `&NetworkIds` бесплатен и общий.
- `ResourceLifecycle::record()` — три `u64`/счётчика и `VecDeque` ёмкостью 64; без аллокаций после
  прогрева (первый рост истории происходит один раз).
- `WorkEpoch` — 48 bytes, `Copy`, сравнение — одно `==`.
- `BoundedWorkQueue::push()` — одна аллокация `PreparedWork` в `VecDeque` (ёмкость задаётся
  `with_limits`), `size` не измеряет heap автоматически — вызывающий является byte-budget authority.
- `SessionViews::resources_mut()` — деструктуризация без копий и без аллокаций.
- `retain_valid()` — один проход по очереди, пересчёт `bytes`; queue очищается за O(n).
- Harness: `cargo run -p sl-game --release --example resource_bench -- 200000`.

Реальные сравнительные замеры не выполнялись: во время аудита шли сборки других агентов, а
задача требовала не запускать сравнительные бенчмарки. Поэтому утверждений об ускорении нет.

---

## 11. Метрики для Runtime Monitor

| Метрика | Источник |
|---|---|
| `resource_count` | `RESOURCE_DECLARATIONS.len()` (9) |
| `world_id` | `Session::world_id()` |
| `lifecycle_generation` | `ResourceLifecycle::generation()` |
| `plan_revision` | `ResourceLifecycle::plan_revision()` |
| `lifecycle_counts[event]` | `ResourceLifecycle::count()` |
| `lifecycle_history_depth` | `ResourceLifecycle::history().len()` (≤64) |
| `lifecycle_nested_rejects` | false от `begin()` (needs counter at adapter) |
| `work_queue_len`, `work_queue_bytes`, `work_queue_capacity`, `work_queue_byte_budget` | `BoundedWorkQueue` |
| `work_rejected_stale` | возвращаемое значение `retain_valid()` |
| `work_rejected_full`, `work_rejected_byte_budget` | `QueueError` в adapter |
| `prepare_ns`, `commit_ns` | harness/adapter timers |
| `graph_generation`, `graph_id`, `plan_stages` | `GraphCache`/`DependencyGraph` агента 02 |
| `owner_scope_violations` | `AccessViolation` агента 02 |

---

## 12. Реально выполненные проверки

| Проверка | Результат |
|---|---|
| `cargo fmt --all` | PASS |
| `cargo clippy -p sl-game -p slrusted --all-targets -- -D warnings` | PASS, без предупреждений |
| `cargo test -p sl-game --lib` | PASS, **491** тест, 0 failures |
| `cargo test -p sl-game --test resource_parallelism` | PASS, **3** теста |
| `cargo test -p sl-game --doc` | PASS, **3** compile-fail теста |
| `cargo test -p sl-game --lib --tests --examples --no-run` | PASS, все цели компилируются |
| `cargo check -p slrusted` | PASS |
| `git diff --check` | PASS (см. финальную проверку перед коммитом) |

Клиент не запускался; push, merge, rebase не выполнялись; чужой worktree не изменялся.

---

## 13. Оставшиеся ограничения

1. Разделение всё ещё в основном декларативное: нет system-level borrow контрактов.
2. `SessionViews` — широкие проекции; для тонкого планировщика нужны узкие APIs.
3. Большинство игровых операций требует `&mut Session` и внешних `World`/`MirrorServer`/`Players`.
4. Production parallel execution не включён; нет второго графа зависимостей и своего runtime.
5. SLForge-события остаются синхронными и owner-thread; typed resource capabilities пока нет.
6. `ResourceDeclaration::reads/writes` нуждаются в аудите конкретных систем агентом 02/08.
7. Клиентская приёмка и comparative benchmarks не проводились.

**Итог: NOT_READY_FOR_INTEGRATION.** Архитектура подготовлена как безопасный фундамент и
исправленный контракт hand-off, но не как готовая многопоточная игровая архитектура.
