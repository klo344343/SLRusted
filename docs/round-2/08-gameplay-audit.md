# Round 2 — агент 08: глубокий аудит игровых систем

| Поле | Значение |
|---|---|
| Дата | 29 ноября 2026 года |
| Ветка | `arch/round2-08-gameplay` |
| Старт аудита | `41f032325f79d7cf90d08cbacf6748ec51e6c2c6` |
| Базовая реализация | `8897e9254e8de364138ec49af0e42ae97dbc7ac6` |
| База для сравнения | `8543b9b3852277b30321ed0a0b20803c8413e80c` |
| Предыдущий отчёт | [docs/round-2/08-gameplay.md](08-gameplay.md) |

## Методология

Аудит проводится read-only по чужим worktree и с целевыми проверками только в зоне `sl-game`.
Каждое утверждение о порядке, ресурсах и частотах сверяется с фактическим кодом `Session`
(`update_with_doors`, строки 4830–4904), а не с декларацией реестра. Полный workspace повторно не
запускается; используются `cargo test -p sl-game`, строгий Clippy и fmt. Игровой клиент не
запускался, push/merge/rebase не выполнялись.

### Сводка найденных дефектов

| № | Серьёзность | Дефект | Исправление |
|---|---|---|---|
| 1 | HIGH | `Cooldown::is_ready` использовал `now >= last_use + duration` вместо исходного `now - last_use >= duration`; на границах `(1.0, 1.4)`, `(2.0, 2.4)`, `2^53`, `+inf` давал лишний position override | Возвращено исходное выражение; дифференциальные и генеративные тесты (256 последовательностей × 16 шагов) |
| 2 | HIGH | В реестре отсутствовали `Scp0492`, `Scp096`, `Scp106`, `Scp939`, `Tantrums` — игровая логика, спрятанная под send tick | Добавлены 5 спецификаций; `NETWORK_TICK_GATED_GAMEPLAY.len() == 7` в тесте |
| 3 | MEDIUM | `NetworkGatedAbilities` и `Escapes` объявлены `Fixed(HZ_60)`, хотя вызываются внутри `if tick` от `send_cooldown` | Переведены на `Rate::ReplicationTick` с комментарием о factual call site |
| 4 | MEDIUM | 6 активных систем объявляли `parallel_plan=true` и ссылались на несуществующие plan-буферы, хотя мутируют состояние inline | Флаг снят; тест `active_systems_do_not_claim_parallel_execution` запрещает его для всех активных систем |
| 5 | MEDIUM | `StaminaInput` с NaN `now - regen_since` падал в `AnimationCurve::evaluate` (`expect("time is inside the curve")`) | NaN → регенерация 0; конечные и бесконечные часы сохраняют базовую арифметику; 512 генеративных шагов + тест нефинитных часов |
| 6 | MEDIUM | `ExpiryPlan` не перепроверял запись на commit: при разделении plan/apply удалённый или продлённый эффект мог быть применён из устаревшего плана | Добавлен `still_expired`; тесты на порядок `HashMap`, наборы и устаревшие записи |
| 7 | LOW | У 20+ систем занижены `reads`/`writes`, отсутствовал ресурс состояния репликации | Добавлены недостающие ресурсы и `GameplayResource::ReplicationState`; уточнён `Firearms` → `PerGameplayFrame` |

## 1. Реестр игровых систем

Фактический реестр (`crates/sl-game/src/systems/mod.rs`) содержит **52 спецификации**:

- **46** активных систем в `LEGACY_ORDER` (точный порядок `Session::update_with_doors`);
- **2** outer-системы (`MapTransit`, `DoorAnimation`), запускаемые из `main.rs` вне `Session`;
- **4** системы `Phase::Proposed` (`CooldownTimers`, `ScpAiDecision`, `DamageSettlement`,
  `EffectsApply`) — точки интеграции, не подключённые к production.

`SystemId` и `GameplayResource` — **enums**, а не строки или числа. `SystemSpec` имеет ровно поля
`id, phase, reads, writes, plan_writes, rate, lifecycle, event, parallel_plan`. Отдельной функции
`validate_system_registry()` в реестре нет; целостность проверяют тесты
`every_legacy_system_has_exactly_one_spec` и `every_active_session_system_is_in_legacy_order`.
Значения `Phase = {Outer, PendingSync, World, Effects, Hazards, Dynamics, Physics, Replication,
Deferred, NetworkGated, Close, Proposed}`, `Lifecycle = {Server, Round, Player, NetworkObject,
Item, Effect}`, `EventSource = {None, ClientCommand, TimerDeadline, Lifecycle, StateChange,
NetworkSend}`.

Реестр — **чисто декларативный контракт**: он не владеет потоками, очередями, часами и состоянием
игры. Авторитетное применение результатов остаётся в однопоточном owner. Никакого второго
runtime, worker pool, CLR в worker-потоках или `Mutex<Session>` не добавлено.

## 2. Порядок исполнения

`LEGACY_ORDER` зафиксирован по коду базового коммита и не изменён. Он в точности повторяет
последовательность вызовов в `Session::update_with_doors`: pending-синхронизация → мир → эффекты →
hazards → dynamics → physics → replication → deferred actions → network-gated блок → close-фаза.

`PROPOSED_ORDER` остаётся **декларацией и не подключается к production**. Перестановки меняют
observable-поведение:

- `Movement` и `Firearms`: сейчас выстрел обрабатывается до движения; перенос выстрела после
  movement/damage меняет позицию попадания и порядок damage-событий;
- `HitboxPose` и `Damage/Effects`: изменение позы до/после выстрела меняет hitbox;
- `Round/Waves`: порядок завершения раунда и спавна волн влияет на available players;
- `Replication`: отправка до завершения всех мутаций меняет содержимое пакетов и SyncVar-порядок.

Доказательств эквивалентности (golden trace / differential test с реальным клиентом) для этих
перестановок нет. Поэтому proposed-пайплайн остаётся в `Phase::Proposed`, а его системы не
участвуют в `LEGACY_ORDER`.

## 3. Чистые вычисления

### Cooldown

Исходное выражение `now - last_use >= duration` сохранено. Перезапись как
`now >= last_use + duration` меняет результат на границе из-за округления: тесты фиксируют пары
`(1.0, 1.4)`, `(2.0, 2.4)` и BigInt-границу `2^53`, плюс `+inf`/`-inf` и 256 генеративных
последовательностей с шагами в ulp. `last_use` хранится битово точно, включая большие magnitudes.

### Stamina

`systems::stamina::advance` — чистая функция с явными входами (`StaminaInput`) и выходами
(`StaminaOutput`). `Stamina::update_with_regen` лишь применяет результат и обновляет stopwatch в
исходном порядке. Для конечных и бесконечных часов формула побайтово совпадает с базовой; единственное
изменение — NaN elapsed time больше не попадает в `AnimationCurve` и даёт нулевую регенерацию.
Генеративный тест сравнивает 512 случайных шагов с базовой последовательной формулой.

### ExpiryPlan

Сканирование карты истекающих эффектов вынесено в `effect_plan::plan_into`, применение остаётся в
`Effects::advance`. Порядок обхода `HashMap` **сохранён как есть** (не сортируется): тест
сравнивает план с последовательным сканом. Добавлен `still_expired` — проверка authoritative-состояния
на commit, чтобы будущее разделение plan/apply не применяло удалённый или продлённый эффект.

## 4. Зависимость gameplay от сетевого тика

Фактический call site в `session.rs` (строки 4883–4892): `let tick = self.distribute_positions(...)`,
затем внутри `if tick` вызываются `send_radio_positions`, `update_abilities`, `update_scp0492/096/
106/939`, `update_tantrums`, `update_escapes`. То есть **9** систем используют send cooldown:

- **законно** (репликация): `PositionReplication`, `RadioPositionSync`;
- **незаконно** (игровая логика): `NetworkGatedAbilities`, `Scp0492`, `Scp096`, `Scp106`,
  `Scp939`, `Tantrums`, `Escapes` — константа `NETWORK_TICK_GATED_GAMEPLAY`.

Последствия: при низком send rate AI SCP, побеги и способности работают реже, зависит от сети,
а не от симуляции; при high rate — чаще. Реестр теперь честно помечает их `Rate::ReplicationTick`,
но **не меняет поведение** — исправление частоты потребует отдельного решения и golden-trace.

Домены часов (сверены с кодом):

- **simulation**: эффекты, мотор, объекты карты, лекарства, pickup dynamics, фаза hitbox;
- **wall**: send cooldown, таймер раунда/волн, escape/alive-time, cooldowns движения, удержание
  гранат;
- **mixed**: `Movement`, `HitboxPose`, HumeShields, гранаты (часть операций на scaled time,
  часть на wall time).

Любой перенос этих систем в другой домен или на другой тик меняет поведение и требует
дифференциальной проверки.

## 5. Безопасность параллельного исполнения

Протокол `prepare → execute → validate → commit` поддерживается только в реестре как описание
будущих этапов. Сейчас все активные системы мутируют состояние inline, поэтому ни одна из них не
имеет права на `parallel_plan=true`; это закреплено тестом. Единственные параллельные вычисления —
чистые функции `advance`/`plan_into`/`is_ready` с приватными буферами (`EffectsPlan` и proposed
планы), а их результаты применяются строго в owner-порядке.

`still_expired` закрывает риск устаревшего плана: если между plan и commit эффект удалён или
продлён, запись игнорируется. В текущем коде plan и commit находятся в одном scope, поэтому это
превентивная защита, а не изменение поведения.

Дополнительные границы:

- физика требует порядка owner → broadcast → apply; реестр только помечает `Phase::Physics`;
- репликация обязана отправлять данные после commit и в порядке net-id slot; реестр помечает
  `EventSource::NetworkSend`, но сам протокол не меняет;
- SLForge `BeforeDamage` остаётся синхронным owner-thread хуком; приоритет plugin EventBus не
  является приоритетом планировщика.

## 6. Согласование с готовыми компонентами

Прочитаны read-only отчёты (точные SHA): 01 `756c8c0eeb560b1e387b58bb44ffdfdc8fcbe7c4`,
02 `eb570f0bbe5c1de326223b2233474c51ddd4faf2`, 04 `9e1c945370d18e05456bfa3f88e695ecfc82af3b`,
05 `38eb2f5365c09219f7c2d54f97aab323691129a7`, 06 `f8e3c4ed0059d70cd9930e8d425f6bb7b12c2962`,
07 `f594b5c58cc9f53ed54b7f1fd485d1be52210c3e`, 10 `8543b9b3852277b30321ed0a0b20803c8413e80c`.

### Сохраняющие конфликты

| Конфликт | Суть |
|---|---|
| Числовые ID | Здесь `SystemId` — enum; у 02 `SystemId(u32)`, у 05 `SystemId(u16)`. Нужен mapping-адаптер, причём 02↔05 тоже не совпадают |
| Ресурсы | У 01 `ResourceGroup` (9 семантических групп) и частичный `SessionViews` (27/173 полей); здесь `GameplayResource` — игровые имена + plan-буферы. Общей идентичности нет |
| Зависимости | `SystemSpec` не имеет поля `dependencies`; у 02 DAG строится только по явным `SystemDecl.dependencies`, а `reads/writes` — лишь конфликты |
| Порядок commit | Здесь `LEGACY_ORDER`; у 02 commit по `SystemId`, у 04 по `Admission.sequence`, у 01 по `Stage::commit_order()`, у 10 по `DispatchPhase::Commit`. Нужен один адаптер порядка |
| Расписание | `Rate`/`TargetRate` нужно маппить в 05 `Schedule::{Fixed, Legacy, EventDriven, Always}` и `ClockDomain::{Wall, Simulation}`; по умолчанию остаётся `Legacy` до golden-trace |
| Owner-only / SLForge | У 10 все декларации `owner_only`, `ResourceGate` — `!Send`/`!Sync`; здесь нет поля owner scope. CLR и `BeforeDamage` остаются на owner-потоке |
| Эпохи | У 01 `WorkEpoch` (world/generation/plan/player/object/input); здесь epoch-полей нет и не должно быть. Нельзя смешивать `GraphCache`, `DependencyGraph` и `ResourceLifecycle` generation |
| Физика/репликация | 06 требует `BatchStamp`/`QueryOwner`, 07 — отправку только после commit и в net-id order; реестр это только помечает |

### Что остаётся в `sl-game`, а что выносится в адаптеры

**Локально:** enum'ы `SystemId`/`GameplayResource`, метаданные `SystemSpec`, фазы и lifecycle,
`LEGACY_ORDER`, `NETWORK_TICK_GATED_GAMEPLAY`, `PROPOSED_ORDER`, `by_id`, `erroneously_network_gated`,
семантика plan-буферов.

**Вне `sl-game`:** адаптер реестра → `SystemDecl` (02) с зависимостями и числовыми ID; адаптер
`Rate` → `Schedule`/`ClockDomain` (05); адаптер ресурсов → `ResourceGroup`/`WorkEpoch` (01);
адаптер owner-only `DispatchPhase`/`ResourceGate` (10); единый адаптер commit-порядка. 9 групп 01
нельзя складывать в gameplay-enum'ы; `SessionViews` не является полной `Session`.

### Телеметрия Runtime Monitor (требования к адаптерам)

`sched_*`: `mode`, `health`, `budget_fraction`, `budget_ns`, `worker_quota`, `raw_pressure`,
`pressure`, `overload_subsystem`, `available_core_micros`, `allocated_core_micros`,
`workers_total`, `workers_busy`, `scheduling_delay_micros`, `deadline_misses`, `lock_wait_micros`,
`queue_limit_exceeded`, `mandatory_deferred`, `suppressed_diagnostics`, `Diagnostic`;
`resource_*`: `resource_count`, `world_id`, `lifecycle_generation`, `plan_revision`, `work_queue_*`,
`graph_generation`, `graph_id`, `plan_stages`, `owner_scope_violations`;
`multirate_*`: `ClockMetrics` (missed ticks/backlog/silent reset, legacy golden-trace, replication
wall-clock); `sl_physics_batch_*`: размер/длительность/ошибки валидации/stale stamp/commit;
`replication_*`: snapshot lifecycle, net-id slot order, глубина outgoing queue, backpressure,
`EntityStateExecutor`; `plugin_*`: `plugin.time_ms{plugin_id,phase}`, `take_cost_snapshot()`.

## 7. Частоты игровых систем

Источник — фактический `Rate` в спецификациях (не целевые `TargetRate`, если это `Fixed`). Всего
48 активных+outer систем; 4 proposed указаны отдельно.

| Частота | Системы |
|---|---|
| `PerGameplayFrame` (~60 Гц в обычном сервере) | FacilityTimers, Intercom, Workstations, Disarming, Searches, AdminToys, Sss, **Firearms**, CollisionPrepass, HitboxPose, PerFrameSubroutines, RoundEnd, Cassie, MapTransit, DoorAnimation |
| `ReplicationTick` (`send_cooldown`) | PositionReplication, RadioPositionSync, **NetworkGatedAbilities, Scp0492, Scp096, Scp106, Scp939, Tantrums, Escapes** |
| `Fixed(HZ_60)` | Generators, EffectsExpiry, Decontamination, EffectTicks, Warhead, MedicineTimers, InventoryTimers, ItemMechanics, HumeShields, PocketDimension, Scp079, Tesla, Deadman |
| `Fixed(HZ_50)` | PickupDynamics, Grenades |
| `Fixed(HZ_128)` (цель, не текущая частота) | Movement |
| `EverySecond` | RoundTimer |
| `Event` (проверка очереди каждый кадр) | PendingJoinSync, PendingInventorySync, PickupClaims, EffectSideEffects, StatsFlush, DeferredActions, Waves |
| Proposed (не подключено) | CooldownTimers (`Event`), ScpAiDecision (`Fixed(HZ_60)`), DamageSettlement (`PerGameplayFrame`), EffectsApply (`PerGameplayFrame`) |

Жирным выделены системы, у которых частота исправлена по фактическому call site в ходе аудита.
`HZ_255` зарезервирован для сбора input-intent и не используется активными системами.

## 8. Производительность

Добавлен ручной data-free harness `systems::benchmark` (20/64/100 игроков), запуск:

```sh
cargo test --release -p sl-game --lib systems::benchmark -- --ignored --nocapture
```

Результаты последнего прогона (медианы in-process, только для сравнения на этой машине и сборке;
из-за шума соседних процессов числа заметно плавают — ранний прогон давал, например, 17–44 µs на
100 игроках против 28–69 µs сейчас):

| Игроков | registry lookup | expiry plan | stamina | cooldown | ordered commit |
|---|---|---|---|---|---|
| 20 | 3 µs / 20 | 7.9 µs / 256 | 48.7 µs / 5120 | 1.6 µs / 5120 | 9.3 µs / 256 |
| 64 | 11.8 µs / 64 | 26.7 µs / 256 | 187.7 µs / 16384 | 7.3 µs / 16384 | 30.1 µs / 256 |
| 100 | 28.4 µs / 100 | 65.5 µs / 256 | 536 µs / 25600 | 16.4 µs / 25600 | 68.9 µs / 256 |

Harness не инстанцирует `Session`, `World`, физику или Mirror и **не является бюджетом серверного
тика**. Сравнение «до/после» с реальным планировщиком: `NOT_MEASURED` (планировщик не подключён).

## 9. Завершение

Проверки после исправлений:

- `cargo fmt --all -- --check` — чисто;
- `cargo clippy -p sl-game --all-targets -- -D warnings` — без предупреждений;
- `cargo test -p sl-game --lib systems:: --no-fail-fast` — 23 passed, 0 failed, 1 ignored (ручной benchmark);
- `cargo test -p sl-game --all-targets --no-fail-fast` — 106 suites, 1064 passed, 0 failed, 1 ignored, exit 0;
- `git diff --check` — чисто;
- `data/` в этом worktree отсутствует: data-зависимые тесты возвращаются досрочно и считаются
  `ok`. Это **не** полноценная проверка игровых механик или клиентского wire-поведения.

**Ограничения:** клиент не запускался (по правилу проекта); golden-trace и A/B-сравнение
планировщика не проводились; чужие worktree не изменялись; push/merge/rebase/cherry-pick не
выполнялись.

### Итоговый статус: `NOT_READY_FOR_INTEGRATION`

Реестр и чистые вычисления готовы как **декларативный контракт** для интеграторов, но production
планировщик подключать нельзя: нет явных зависимостей, адаптеров к 01/02/04/05/10, legacy/differential
валидации перестановок и измеренного выигрыша. `PROPOSED_ORDER` остаётся не подключённым. Ближайшие
шаги: адаптеры + явные зависимости → golden-trace → A/B-бенчмарк → только затем изменение
production-порядка и частот network-gated систем.
