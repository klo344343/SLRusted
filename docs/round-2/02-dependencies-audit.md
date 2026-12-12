# Агент 02 — Deep Architecture Audit: `sl-dependencies`

- Ветка: `arch/round2-02-dependencies`.
- Рабочая папка: `D:\SLRusted-round2\02-dependencies`.
- Реализация, которая аудировалась: `4b36066a2ae99420edd842abf0f6305baef4f108`
  (`Add resource dependency graph crate`).
- Push, merge, rebase, изменение `main`, запуск игрового клиента и запуск сервера не выполнялись.
- Чужие модули (`sl-game`, `slrusted`, Resource Architecture, Worker Pool, Scheduler) не
  изменялись: они изучались только read-only для контракта интеграции.

## 1. Что проверялось и что исправлено

| # | Серьёзность | Найденная проблема | Исправление | Регрессионный тест |
|---|---|---|---|---|
| 1 | Высокая | DAG хранил синтетические рёбра конфликтов. Они не являются обязательными зависимостями, раздувают граф и требуют поиска достижимости для каждой пары систем. | Конфликты стали парным ограничением при формировании этапа. `edges` содержит только явные `depends_on`. | `conflicts_do_not_create_extra_dependencies`, `complex_transitive_dependencies_are_respected` |
| 2 | Высокая | `ExecutionPlan::stage_of()` сканировал все этапы линейно: O(S) на каждый запрос планировщика. | Добавлен `stage_index: BTreeMap<SystemId, usize>`, поиск стал O(log S). | `random_*` property-тесты проверяют `stage_of()` для всех систем; `empty_graph_and_resource_free_systems_are_valid` |
| 3 | Высокая | `AccessScope` был `Clone`, что позволяло дублировать scope и получать несколько `UsageReport` для одного запуска системы. | `Clone` удалён. Один запуск = один scope = один `finish()`. | `boundary_detects_undeclared_and_mismatched_access`, `scope_is_bound_to_one_graph_build` |
| 4 | Высокая | `OwnerScope` не проверял, что он создан на потоке-владельце; `!Send` сам по себе не доказывает, что токен/scope не создан на рабочем потоке. | Введён `OwnerToken` (`!Send`, `!Sync`) с привязкой к `ThreadId`; `OwnerScope::begin(system, graph, token)` проверяет текущий поток. | `owner_token_binds_to_the_current_thread`, `owner_thread_systems_are_never_worker_tasks` |
| 5 | Средняя | Scope не был привязан к конкретной сборке графа: после перестройки графа можно было формально использовать scope, созданный для прежнего набора деклараций. | `AccessScope<'g>` / `OwnerScope<'g>` заимствуют `&DependencyGraph`; добавлены `id()`, `graph_id()`, `is_valid_for()`. | `scope_is_bound_to_one_graph_build` |
| 6 | Средняя | `GraphCache` на каждом тике клонировал и сортировал декларации для канонического ключа, а перестановка деклараций вызывала перестройку. | Cache hit стал точным поэлементным сравнением срезов без аллокаций и сортировки; перестановка перестраивает граф, но даёт идентичный план. | `graph_cache_hits_are_exact_and_allocation_free`, `plan_and_commit_order_are_stable_across_declaration_order` |
| 7 | Средняя | В новом методе `transitive_dependents()` обход шёл по обратным рёбрам и возвращал prerequisites вместо dependents. | Обход переведён на прямые рёбра `edges`. | `transitive_dependents_support_failure_handling` — тест сначала упал, после исправления проходит |
| 8 | Низкая | Документация утверждала, что конфликты представлены как рёбра порядка, и не описывала новый owner/contract. | Обновлены `lib.rs`, `diagnostics.rs` и оба отчёта в `docs/round-2/`. | Проверка документации вручную; публичные сигнатуры компилируются в тестах |

Отдельно проверен вопрос циклов от сочетания явного порядка и конфликтов: в старой реализации
конфликтное ребро добавлялось только если не существовало пути ни в одну сторону, поэтому
ложного цикла создано не было. После удаления синтетических рёбер такой класс ошибок
исключён структурно: конфликт не может стать ребром DAG.

## 2. Корректность графа

Проверенные инварианты:

- явные зависимости соблюдаются и в параллельном плане (`stage_of(dep) < stage_of(system)`),
  и в `sequential_order()`;
- конфликтующие системы (`Read+Write`, `Write+Write`) никогда не попадают в один stage;
- несколько читателей одного ресурса спокойно делят stage;
- системы без ресурсов допустимы, пустой граф даёт пустой план;
- дубликаты ID/имён/доступов/зависимостей, нулевые ID, неизвестные ресурсы и зависимости
  отклоняются до построения плана;
- результат не зависит от порядка регистрации систем и ресурсов: при перестановке план
  совпадает;
- явный порядок всегда перебивает разрешение по `SystemId`: если игровая логика требует
  `2 -> 1`, правило конфликта не переворачивает его;
- независимые системы не сериализуются без необходимости: совместимые worker-системы
  попадают в один параллельный stage;
- owner-системы не становятся worker-задачами; две независимые owner-системы могут делить
  последовательный owner-stage;
- `commit_order` всегда отсортирован по `SystemId` и совпадает с порядком `systems()`;
- для ошибки одной задачи `transitive_dependents()` возвращает только системы с явной
  зависимостью, а не соседей по конфликту.

Генеративные проверки (`tests/property.rs`, детерминированный xorshift, без внешних crates):

- малые: 128 графов, 1–24 системы, до 6 ресурсов, различная плотность и 25% циклов;
- средние: 8 графов, 40–100 систем, 8 ресурсов;
- большой: один граф на 1000 систем, 16 ресурсов;
- для каждого ациклического случая проверяются все инварианты выше плюс повторное построение
  из перестановленных деклараций;
- для каждого циклического случая цикл независимо детектируется простым алгоритмом Кана по
  сырым декларациям, и граф обязан вернуть `GraphError::Cycle`.

## 3. Безопасность параллельного исполнения

- `AccessScope<'g>` принимает только системы с `ExecutionContext::Worker`; owner-система
  отклоняется через `WrongContext`.
- `OwnerScope<'g>` принимает обе категории (последовательный режим должен уметь выполнять
  worker-системы на owner-потоке), но требует `OwnerToken`, созданный на текущем потоке.
- `OwnerScope` и `OwnerToken` содержат `PhantomData<*mut ()>`: они `!Send` и `!Sync`.
  `AccessScope<'g>` остаётся `Send`, потому что worker-задача должна свободно мигрировать
  между рабочими потоками.
- Scope заимствует граф, поэтому не может пережить объект графа; `graph_id()` и
  `is_valid_for()` закрывают случай с несколькими одновременно существующими сборками.
- Публичный интерфейс не позволяет превратить декларацию в доказательство безопасности
  заимствований Rust: это дополнительная проверка учёта доступа. Реальная память должна оставаться за Resource
  Architecture (типизированные borrow/владение или подготовленные данные).
- `commit_order` фиксирован и не зависит от порядка завершения задач. При отказе задачи
  исполнитель обязан пропустить `transitive_dependents(system)`; системы из того же stage,
  связанные только конфликтом, можно продолжить, если у них нет неудавшегося prerequisite.

Попытки обхода через публичные API, которые были проверены:

- `AccessScope::begin` для owner-системы возвращает `WrongContext`;
- чтение/запись незадекларированного ресурса — `Undeclared`;
- write по read-декларации — `ModeMismatch`;
- использование scope из другой сборки графа — `is_valid_for() == false`;
- передача owner scope/token в worker — блокируется `!Send` на уровне типов;
- клонирование `AccessScope` — невозможно, тип не реализует `Clone`.

## 4. Производительность и память

Обозначения: `S` — системы, `R` — ресурсы, `A` — суммарные access declarations,
`D` — явные зависимости, `k` — число stage, `a` — среднее число ресурсов на систему,
`m` — максимальный размер stage.

| Операция | Сложность | Комментарий |
|---|---|---|
| `DependencyGraph::build` — валидация | O(R log R + S log S + A log a + D log d) | BTreeMap/BTreeSet, сортировка нормализованных деклараций |
| Проверка цикла | O(S + D) | DFS с цветами; путь цикла восстанавливается один раз |
| `build_plan` | O(S² + S²·a) в худшем случае, обычно O(S·k + C·a) | жадный выбор совместимых систем; `C` — число проверенных пар |
| `can_share_stage` | O(log D + a log a) | прямое ребро + пересечение access maps |
| `ExecutionPlan::stage_of` | O(log S) | после добавления `stage_index` |
| `GraphCache::get_or_build` hit | O(R + A + D) | сравнение срезов, без хэширования, сортировки и аллокаций |
| `GraphCache::get_or_build` miss | build + O(R + A + D) | копирование деклараций в ключ |
| `transitive_dependents` | O(D log S) время, O(S) память | BFS по явным рёбрам |
| `block_reasons` | O((S + D) log S + m·(S + D) log S) в худшем случае | поиск пути + объяснение `StageSeparation` |
| `parallelism_report` | O(S²·m·(S + D) log S) в худшем случае | только диагностика, не горячий путь |

Память графа: O(R + S + A + D) под декларации и рёбра плюс O(S) под план
(`systems` и `commit_order` хранят по копии `SystemId` на систему, `stage_index` ещё одну
запись на систему) и O(D) на reverse edges. `GraphCache` дополнительно хранит копию срезов
деклараций. На тике при cache hit новых аллокаций в crate нет; `block_reasons()` и
`transitive_dependents()` выделяют временные `Vec`/`BTreeSet` и должны вызываться только при
ошибках/диагностике.

Прежняя стоимость `stage_of` была O(S), а планирование конфликтов включало O(S²·(S+D)) на
поиск достижимости; оба источника квадратичной/кубической работы устранены.

### Benchmark harness

Подготовлен `crates/sl-dependencies/examples/plan_benchmark.rs`:

```powershell
$env:CARGO_TARGET_DIR = 'D:\SLRusted-round2\02-dependencies\.cargo-target-agent02'
$env:CARGO_BUILD_JOBS = '2'
cargo run --release -p sl-dependencies --example plan_benchmark -- --all
```

Поддерживаются `--sizes 10,50,100,250,500,1000`, `--scenarios build,cache-hit,stage-of,block-reason`,
`--iterations N` и `--seed N`. Генератор детерминирован, вывод — CSV с checksum, чтобы
результат нельзя было случайно «оптимизировать» удалением работы. Harness скомпилирован
через `cargo clippy --all-targets`, но **сравнительные benchmarks не запускались**: другие
агенты могли выполнять активные сборки. Интегратор должен запускать его в спокойном окне.

## 5. Реальные системы SLRusted и пример графа

Изучено read-only; production-код не менялся.

| Подсистема | Точки входа |
|---|---|
| Main loop | `crates/slrusted/src/main.rs`: `run()`, `loop` ( console/query → config reload → network receive → events → send → idle/rate → auth fixed step → gameplay → restart → preauth ) |
| Rate/idle | `crates/sl-game/src/idle.rs`: `SimulationClock::advance`, `IdleMode::{simulation_time,set_normal_tickrate,set_settings,gameplay_due}`; `Session::set_tickrate` |
| Gameplay orchestrator | `crates/sl-game/src/session.rs`: `Session::update_with_doors` (фактический owner-thread apply) |
| Movement | `crates/sl-game/src/session/movement.rs`: `update_movement`, `update_motor`; `crates/sl-game/src/fpc.rs`: `write_positions`, `SyncData::delta` |
| Firearms/combat | `crates/sl-game/src/session/firearms.rs`: `firearm_owner_context`, `rebuild_firearm_context_scratch`, `process_firearms`; `crates/sl-game/src/inventory.rs`: `update_with_contexts`; `crates/sl-game/src/session/hitreg.rs`: `fire`, `update_hitbox_motion` |
| Damage/effects | `crates/sl-game/src/session.rs`: `deal_damage`, `update_effect_ticks`; `crates/sl-game/src/damage.rs`: `apply_damage`, `Health`, `Ahp`; `crates/sl-game/src/effects.rs`: `Effects::advance`, `take_ticks_into` |
| Physics/vision | `crates/sl-physics/src/lib.rs`: `PhysicsWorld::{raycast,sphere_cast,overlap_sphere,...}`; `crates/sl-game/src/vision.rs`: `Vision::unobstructed`, `is_looking`; `crates/sl-game/src/collision.rs`: `build_collisions` |
| Replication | `crates/mirror-proto/src/component.rs`: `SyncVars::set/clear_dirty`, `serialize_server`; `crates/sl-net/src/world.rs`: `World::prepare_tick`, `ensure_packed`, `entity_states_packed` |
| SCP logic | `crates/sl-game/src/scp173.rs`, `scp106.rs`, `scp096.rs`; `crates/sl-game/src/session/{scp106,scp096,tantrum}.rs`; `Session::update_abilities` |
| Inventory | `crates/sl-game/src/inventory.rs`: `Inventories::{update_with_contexts,take_outbox,take_item_messages}` |
| SLForge | `crates/sl-plugin-api/src/lib.rs`: `EventBus::{subscribe,dispatch}`, `BeforeDamage`; `crates/slrusted/src/slforge.rs`; `crates/slforge-inprocess/src/production.rs::attach` |

Пример графа (символические ID; числа и имена ресурсов задаёт Agent 01):

```rust
// Prepare: worker systems read current authoritative snapshots and write prepared commands.
SystemDecl::new(S_PHYSICS_SNAPSHOT, "physics_snapshot", Worker,
    vec![read(R_FACILITY), read(R_COLLIDERS), write(R_PHYSICS)], vec![]);
SystemDecl::new(S_MOVEMENT_PREPARE, "movement_prepare", Worker,
    vec![read(R_FPC), read(R_ROLES), read(R_EFFECTS), read(R_INVENTORY),
         read(R_PHYSICS), write(R_MOVEMENT_PLAN)], vec![S_PHYSICS_SNAPSHOT]);
SystemDecl::new(S_INVENTORY_TICK, "inventory_tick", Worker,
    vec![read(R_ROLES), read(R_EFFECTS), read(R_INVENTORY), write(R_ITEM_EFFECTS)], vec![]);
SystemDecl::new(S_FIREARM_PROCESS, "firearm_process", Worker,
    vec![read(R_ROLES), read(R_FPC), read(R_ITEM_EFFECTS), write(R_SHOT_EVENTS)],
    vec![S_INVENTORY_TICK]);
SystemDecl::new(S_HITREG, "hitreg", Worker,
    vec![read(R_MOVEMENT_PLAN), read(R_PHYSICS), read(R_ROLES), write(R_DAMAGE_COMMANDS)],
    vec![S_FIREARM_PROCESS, S_MOVEMENT_PREPARE]);
SystemDecl::new(S_SCP_LOGIC, "scp_logic", Worker,
    vec![read(R_PHYSICS), read(R_FPC), read(R_ROLES), write(R_SCP_COMMANDS),
         write(R_DAMAGE_COMMANDS)], vec![S_MOVEMENT_PREPARE]);
SystemDecl::new(S_EFFECTS_ADVANCE, "effects_advance", Worker,
    vec![read(R_EFFECTS), write(R_EFFECT_TICKS), write(R_DAMAGE_COMMANDS)], vec![]);

// Owner barriers: plugin hooks and authoritative writes must stay on one thread.
SystemDecl::new(S_SLFORGE_BEFORE_DAMAGE, "slforge_before_damage", Owner,
    vec![read(R_PLUGIN_STATE), write(R_DAMAGE_COMMANDS)], vec![]);
SystemDecl::new(S_DAMAGE_APPLY, "damage_apply", Owner,
    vec![read(R_DAMAGE_COMMANDS), read(R_ROLES), write(R_HEALTH), write(R_WORLD_DIRTY)],
    vec![S_HITREG, S_SCP_LOGIC, S_EFFECTS_ADVANCE, S_SLFORGE_BEFORE_DAMAGE]);
SystemDecl::new(S_MOVEMENT_COMMIT, "movement_commit", Owner,
    vec![read(R_MOVEMENT_PLAN), write(R_FPC), write(R_ROLES), write(R_WORLD_DIRTY)],
    vec![S_MOVEMENT_PREPARE, S_DAMAGE_APPLY]);
SystemDecl::new(S_DISTRIBUTE_POSITIONS, "distribute_positions", Owner,
    vec![read(R_FPC), write(R_NETWORK_OUT)], vec![S_MOVEMENT_COMMIT]);

// Commit: replication is a barrier after every writer of WORLD_DIRTY.
SystemDecl::new(S_REPLICATION_PREPARE, "replication_prepare", Worker,
    vec![read(R_WORLD_DIRTY), read(R_FPC), write(R_PREPARED_PACKETS)],
    vec![S_DAMAGE_APPLY, S_MOVEMENT_COMMIT]);
SystemDecl::new(S_REPLICATION_FLUSH, "replication_flush", Owner,
    vec![read(R_PREPARED_PACKETS), write(R_NETWORK_OUT), write(R_WORLD_DIRTY)],
    vec![S_REPLICATION_PREPARE, S_DISTRIBUTE_POSITIONS]);
```

Ключевые свойства примера:

- prepare → execute → commit выражены явными зависимостями; `commit_order` применяет
  prepared damage/position/packets в стабильном порядке, а не по завершению потоков;
- `BeforeDamage` — синхронный SLForge hook, поэтому owner и prerequisite для `DamageApply`;
- hitreg и SCP logic пишут один `DamageCommands`, поэтому не делят stage, но читатели
  `Physics`/`Roles` остаются параллельными;
- replication зависит от всех писателей `WorldDirty`, а не от «каждого тика»: если system
  не запускалась в этой частоте, она просто отсутствует в декларации;
- event-only системы (player joined/leaving, config reload, door change) задаются как
  owner-декларации с зависимостью от потребляющего этапа; при отсутствии события система
  исключается из активного набора.

## 6. Точный контракт для интегратора

### Resource Architecture (Agent 01)

1. Выдать фиксированные `ResourceId` и `ResourceDecl` для всех авторитетных структур
   (`Players`, `Fpc`, `Roles`, `Inventories`, `Effects`, `Physics`, `WorldDirty`, `Health`,
   `PendingActions`, `NetworkOut` и т.д.). ID стабильны между сборками и перезапусками.
2. Реально владеть состоянием и обеспечивать типизированный доступ. Граф не является
   владельцем и не заменяет borrow checker; `AccessScope` — только accounting guard.
3. Декларировать минимальный доступ: `Read` для snapshot, `Write` для подготовленных команд
   и authoritative apply. Лишний `Write` безопасен, но снижает параллелизм.
4. Помечать prepared data и resource generation. При смене набора деклараций или
   `DependencyGraph::id()` все подготовленные результаты предыдущей сборки phải быть
   отброшены до commit.

### Worker Pool (Agent 03)

1. Для каждого `Stage` с `context() == Worker` взять `Stage::systems()` в работу.
   `is_parallel() == true` означает, что системам stage безопасно бежать на нескольких
   потоках; `false` — запускать на одном worker (или последовательно), но не на CLR.
2. Перед запуском каждой системы создать `AccessScope::begin(system, graph)` и направлять
   все чтения/записи в него. Ошибка scope — отказ системы с `AccessViolation`.
3. Результат каждой задачи помечать её `SystemId` и generation графа/ресурсов. результат
   не применяется внутри worker.
4. При ошибке任务 получить `graph.transitive_dependents(failed_id)` и пропустить эти системы
   в текущем plan; conflict-only соседей пропускать не обязательно.
5. Owner-stage и все plugin/CLR callback-пути в worker pool не отправлять.

### Adaptive Scheduler (Agent 04)

1. Формировать активный `&[SystemDecl]` и `&[ResourceDecl]` как срез с фиксированным порядком.
   `GraphCache` делает hit only при точном совпадении срезов; любая перестановка или
   изменение вызывает rebuild.
2. Явные зависимости использовать для игровой семантики. Stability ID — только tie-break
   для конфликтов, у которых нет семантического порядка.
3. Для динамического active set не мутировать готовый `DependencyGraph`: собрать новый через
   `GraphCache` и заменить план атомарно на границе тика; старые prepared results
   аннулировать по `graph.id()`.
4. `block_reasons()` / `parallelism_report()` вызывать только в tooling и при объяснении
   ошибки, не в hot path.
5. Приоритеты SLForge/events задавать явными `depends_on`, а не порядком регистрации.

### Multi-Rate Runtime (Agent 05)

1. Для каждой частотной группы строить отдельный граф/план из соответствующего подмножества
   систем; ID систем и ресурсов общие. Граф не знает про TPS и не создаёт копии состояния.
2. Системы, которые работают реже (inventory snapshot, SCP processing, replication flush),
   связывать с fast-rate потребителями через явные зависимости на barrier-системы.
   Отсутствие системы в текущем типе = её отсутствие в срезе деклараций.
3. `simulation_dt`, idle scale и `tickrate` остаются вне crate: граф планирует порядок, а не
   время. Соответствие generation prepare→commit проверяет runtime.
4. Для event-only систем (config reload, door changes, player joined/leaving, SLForge
   synchronous events) объявлять owner-систему и включать её в активный срез только при
   наличии события; зависимые системы получают prerequisite даже если событие не наступило
   в этот тик (тогда они работают с актуальным snapshot).
5. Барьеры prepare/execute/commit моделируются как stage-зависимости: все производители
   подготовленных команд должны быть prerequisite для owner commit, а commit — prerequisite
   для replication.

### SLForge / plugins

1. `OwnerToken::new()` создаётся один раз на потоке-владельце и не покидает его (`!Send`).
2. Все synchronous callbacks (`BeforeDamage`, connection/player events) идут через
   `OwnerScope::begin(system, graph, token)`, никогда через `AccessScope`.
3. Hook, который может изменить или отменить damage, должен быть owner-системой и явным
   prerequisite для `DamageApply`, иначе результат плагина будет применён после урона.

## 7. Реально выполненные проверки

| Проверка | Результат |
|---|---|
| `cargo fmt -p sl-dependencies` | выполнено; финальный прогон без изменений |
| `cargo test -p sl-dependencies` | финальный прогон: **29 passed, 0 failed** (26 `tests/graph.rs`, 3 `tests/property.rs`), doc-tests 0 |
| Промежуточный `cargo test` | 25 passed, 1 failed (`transitive_dependents_support_failure_handling`); дефект исправлен, повторный прогон зелёный |
| `cargo clippy -p sl-dependencies --all-targets -- -D warnings` | `Finished` без warning; example и оба test target вошли в `--all-targets` |
| `git diff --check` | без ошибок |

Итого индивидуальных запусков тестовых функций за аудит: 55 (26 в первом прогоне + 29 в
финальном). Полная матрица workspace, comparative benchmarks, сетевые/клиентские тесты и
запуск сервера не выполнялись намеренно.

## 8. Оставшиеся архитектурные риски

- Граф не даёт memory safety сам по себе: safety по-прежнему зависит от Resource Architecture
  и от того, что исполнитель действительно направляет доступ через scope.
- Прямой CLR-доступ к миру обходит accounting guard; поэтому CLR жёстко остаётся на
  owner-потоке.
- `SystemId` tie-break детерминирован, но не знает игровую семантику: неверный порядок,
  не заявленный через `depends_on`, граф не обнаружит.
- Жадная группировка может разнести независимые системы из-за третьей системы; это не гонка,
  а потеря parallelism, видимая в `BlockReason::StageSeparation`.
- `block_reasons()`/`parallelism_report()` дороги в худшем случае и не являются API горячего пути.
- Пока `GraphCache` хранит срез деклараций, менять его нельзя без перестройки; точное сравнение
  ловит изменение contents, но не изменение типа/владельца ресурса с тем же ID.
- Owner-stage последователен: ускорение CLR/плагинов за счёт worker pool не предоставляется.
- Выигрыш в TPS не измерен и не заявлен: harness подготовлен, но не запускался.

## 9. Итоговый статус

**READY_FOR_INTEGRATION.**

`sl-dependencies` готов как чистый planning/validation component с воспроизводимыми тестами,
явным контрактом и диагностикой. Он остаётся не подключённым к production-пути: фактическое
внедрение — отдельная работа интеграторов Resource Architecture, Worker Pool, Adaptive
Scheduler и Multi-Rate Runtime с общим прогоном integration-тестов.
