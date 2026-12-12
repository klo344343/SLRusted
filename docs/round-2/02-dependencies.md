# Агент 02 — Resource Dependency Graph

- База: `8543b9b3852277b30321ed0a0b20803c8413e80c`.
- Ветка: `arch/round2-02-dependencies`.
- Рабочая папка: `D:\SLRusted-round2\02-dependencies`.
- Push, merge, rebase и изменение `main` не выполнялись.
- Игровой клиент не запускался; production-путь сервера не изменён.
- Результат глубокого аудита и контракт интеграции: [02-dependencies-audit.md](02-dependencies-audit.md).

## Реализованные изменения

Создан отдельный crate `sl-dependencies` — изолированный компонент планирования и проверки
доступа. Он не владеет игровым состоянием, не создаёт потоки, не зависит от `Session`,
`sl-game` или networking и не подключён к бинарнику `slrusted`.

1. Стабильные числовые идентификаторы `ResourceId` и `SystemId` (ноль зарезервирован как
   невалидный; порядок определяется числовым ID, а не порядком деклараций).
2. Декларации ресурсов и систем: `ResourceDecl`, `SystemDecl`, `ResourceAccess`,
   `AccessMode::{Read, Write}`, `ExecutionContext::{Worker, Owner}`, явные
   `SystemDecl::dependencies` и ограничение на поток-владелец.
3. Валидация деклараций: дубликаты ID/имён, неизвестные ресурсы и зависимости,
   self-dependency, повторные и противоречащие записи доступа, нулевые ID.
4. Проверка конфликтов: `Read + Read` совместимы; `Read + Write` и `Write + Write` запрещают
   общий этап. Явные зависимости всегда имеют приоритет над стабильным ID-разрешением
   конфликта.
5. DAG содержит только явные `depends_on`‑рёбра; конфликты — парное ограничение этапа, а не
   синтетические рёбра. Детерминированное обнаружение цикла возвращает путь цикла.
6. Жадное, стабильное формирование этапов: в worker-этап попадают только системы без явного
   пути и конфликтов между ними; owner-системы никогда не смешиваются с worker.
7. Заранее вычисленный `ExecutionPlan`: `Stage::systems` для параллельного выполнения и
   `Stage::commit_order` (отсортирован по `SystemId`) для упорядоченного применения
   результатов. `sequential_order` даёт корректный последовательный режим.
8. Границы executor: `AccessScope` (worker) и `OwnerScope` (owner thread, `!Send`, с
   `OwnerToken`) проверяют фактические read/write против декларации и выявляют
   Undeclared/ModeMismatch/WrongContext/WrongOwnerThread. Scope связан с конкретной сборкой
   графа через время жизни и `graph_id`.
9. Диагностика `BlockReason`/`PairDiagnostic`: прямой и транзитивный путь зависимости,
   конфликт ресурса, owner-thread ограничение, косвенная сериализация через третью систему.
10. `GraphCache` переиспользует граф при точном совпадении срезов деклараций: cache hit не
    выделяет память и не сортирует. Перестановка деклараций вызывает одну перестройку, но план
    остаётся тем же.
11. `DependencyGraph::transitive_dependents()` отдаёт транзитивных потребителей результата для
    пропуска зависимых систем при ошибке.
12. Воспроизводимый harness `examples/plan_benchmark.rs` для 10/50/100/250/500/1000 систем.

## Изменённые файлы

- `Cargo.lock` — добавлен пакет `sl-dependencies` (workspace member подхватывается glob'ом
  `crates/*`, root `Cargo.toml` не менялся).
- `crates/sl-dependencies/Cargo.toml`.
- `crates/sl-dependencies/src/lib.rs` — crate-документация и инварианты.
- `crates/sl-dependencies/src/ids.rs` — `ResourceId`, `SystemId`.
- `crates/sl-dependencies/src/decl.rs` — декларации и режимы доступа.
- `crates/sl-dependencies/src/graph.rs` — валидация, DAG, этапы, кэш, диагностика.
- `crates/sl-dependencies/src/boundary.rs` — scope-проверки на границе executor.
- `crates/sl-dependencies/src/diagnostics.rs` — причины блокировки параллелизма.
- `crates/sl-dependencies/tests/graph.rs` — 26 integration-тестов.
- `crates/sl-dependencies/tests/property.rs` — 3 генеративных теста (1–1000 систем).
- `crates/sl-dependencies/examples/plan_benchmark.rs` — воспроизводимый benchmark harness.
- `docs/round-2/02-dependencies.md` — этот отчёт.
- `docs/round-2/02-dependencies-audit.md` — отчёт глубокого аудита.

## Архитектурные решения и инварианты

- Один авторитетный мир: граф хранит только идентификаторы и метаданные деклараций, не
  копию состояния и не `Arc<Mutex<...>>`.
- Владение ресурсами остаётся в Resource Architecture. Граф лишь решает, какие системы
  могут исполняться одновременно; реальная память должна защищаться типизированными
  заимствованиями или подготовленными данными.
- Конфликт без явной зависимости разрешается по возрастанию `SystemId` на этапе формирования
  этапа. Если игровая логика требует иного порядка, интегратор обязан объявить `depends_on`;
  граф не угадывает игровую семантику.
- DAG содержит только обязательные зависимости. Конфликт не превращается в ребро, поэтому
  сочетание явного порядка и автоматического разрешения не может создать синтетический цикл.
- Все рёбра направлены от предшественника к последователю. Цикл явных зависимостей — ошибка
  сборки графа, а не ошибочно «разрешённый» план.
- Worker-этап безопасен для параллелизма по декларациям: между любыми его системами нет
  явного пути и нет конфликтующего доступа. Порядок применения результатов фиксирован и не
  зависит от скорости завершения задач.
- Owner-этап может содержать несколько независимых owner-систем, но помечается как
  последовательный; CLR/плагины не попадают в worker-пул. `OwnerScope` имеет
  `PhantomData<*mut ()>` и не является `Send`; `OwnerToken` привязан к потоку создания.
- Scope заимствует граф, на котором создан: компилятор не даёт использовать его после
  исчезновения графа, а `graph_id()` / `is_valid_for()` дополнительно отличают сборки.
- `AccessScope` намеренно не `Clone`: один запуск системы даёт один 보고чий `UsageReport`.
- `GraphCache` сравнивает срезы деклараций поэлементно, а не хэш: на hit нет аллокаций,
  сортировки и риска коллизии. Перестановка деклараций перестраивает граф, но план стабилен.
- План immutable и вычисляется один раз; на тике только читается. Очереди задач и буферы
  результатов в этом crate не растут: их максимальный размер равен числу деклараций.

## Публичные интерфейсы

Точный контракт для одновременно разрабатываемых компонентов (crate `sl_dependencies`):

```rust
// ids.rs
pub struct ResourceId(/* u32 */);
impl ResourceId {
    pub const fn new(raw: u32) -> Self;
    pub const fn get(self) -> u32;
    pub const fn is_valid(self) -> bool;
}

pub struct SystemId(/* u32 */);
impl SystemId {
    pub const fn new(raw: u32) -> Self;
    pub const fn get(self) -> u32;
    pub const fn is_valid(self) -> bool;
}

// decl.rs
pub enum AccessMode { Read, Write }
impl AccessMode {
    pub const fn conflicts_with(self, other: Self) -> bool;
}

pub struct ResourceDecl { pub id: ResourceId, pub name: &'static str }
impl ResourceDecl { pub const fn new(id: ResourceId, name: &'static str) -> Self; }

pub enum ExecutionContext { Worker, Owner }
impl ExecutionContext { pub const fn is_owner(self) -> bool; }

pub struct ResourceAccess { pub resource: ResourceId, pub mode: AccessMode }
impl ResourceAccess {
    pub const fn new(resource: ResourceId, mode: AccessMode) -> Self;
    pub const fn read(resource: ResourceId) -> Self;
    pub const fn write(resource: ResourceId) -> Self;
}

pub struct SystemDecl {
    pub id: SystemId,
    pub name: &'static str,
    pub context: ExecutionContext,
    pub accesses: Vec<ResourceAccess>,
    pub dependencies: Vec<SystemId>,
}
impl SystemDecl {
    pub fn new(
        id: SystemId,
        name: &'static str,
        context: ExecutionContext,
        accesses: Vec<ResourceAccess>,
        dependencies: Vec<SystemId>,
    ) -> Self;
}

// graph.rs
pub struct Stage { /* private */ }
impl Stage {
    pub fn index(&self) -> usize;
    pub fn systems(&self) -> &[SystemId];
    pub fn commit_order(&self) -> &[SystemId];
    pub fn context(&self) -> ExecutionContext;
    pub fn is_parallel(&self) -> bool;
}

pub struct ExecutionPlan { /* private */ }
impl ExecutionPlan {
    pub fn stages(&self) -> &[Stage];
    pub fn is_empty(&self) -> bool;
    pub fn len(&self) -> usize;
    pub fn sequential_order(&self) -> &[SystemId];
    pub fn stage_of(&self, system: SystemId) -> Option<usize>;
}

pub enum GraphError {
    InvalidResourceId(ResourceId),
    InvalidSystemId(SystemId),
    EmptyResourceName(ResourceId),
    EmptySystemName(SystemId),
    DuplicateResource(ResourceId),
    DuplicateResourceName(&'static str),
    DuplicateSystem(SystemId),
    DuplicateSystemName(&'static str),
    UnknownResource { system: SystemId, resource: ResourceId },
    DuplicateAccess { system: SystemId, resource: ResourceId },
    ConflictingAccessModes {
        system: SystemId,
        resource: ResourceId,
        first: AccessMode,
        second: AccessMode,
    },
    UnknownDependency { system: SystemId, dependency: SystemId },
    SelfDependency(SystemId),
    DuplicateDependency { system: SystemId, dependency: SystemId },
    Cycle(Vec<SystemId>), // цикл явных зависимостей с повторной замыкающей вершиной
}

pub struct DependencyGraph { /* private */ }
impl DependencyGraph {
    pub fn build(
        resources: &[ResourceDecl],
        systems: &[SystemDecl],
    ) -> Result<Self, GraphError>;
    pub fn id(&self) -> u64;
    pub fn edge_count(&self) -> usize;
    pub fn resource(&self, id: ResourceId) -> Option<&'static str>;
    pub fn system(&self, id: SystemId) -> Option<&SystemDecl>;
    pub fn systems(&self) -> impl Iterator<Item = &SystemDecl>;
    pub fn plan(&self) -> &ExecutionPlan;
    pub fn explicit_prerequisites(&self, id: SystemId) -> Option<&BTreeSet<SystemId>>;
    pub fn prerequisites(&self, id: SystemId) -> Option<&BTreeSet<SystemId>>;
    pub fn transitive_dependents(&self, id: SystemId) -> Option<BTreeSet<SystemId>>;
    pub fn block_reasons(&self, first: SystemId, second: SystemId) -> Option<Vec<BlockReason>>;
    pub fn parallelism_report(&self) -> Vec<PairDiagnostic>;
}

pub struct GraphBuilder { /* private */ }
impl GraphBuilder {
    pub fn new() -> Self;
    pub fn resource(self, decl: ResourceDecl) -> Self;
    pub fn system(self, decl: SystemDecl) -> Self;
    pub fn build(&self) -> Result<DependencyGraph, GraphError>;
}

pub struct GraphCache { /* private */ }
impl GraphCache {
    pub fn new() -> Self;
    pub fn graph(&self) -> Option<&DependencyGraph>;
    pub fn generation(&self) -> u64;
    pub fn invalidate(&mut self);
    pub fn get_or_build(
        &mut self,
        resources: &[ResourceDecl],
        systems: &[SystemDecl],
    ) -> Result<&DependencyGraph, GraphError>;
}

// diagnostics.rs
pub enum BlockReason {
    ExplicitDependency { path: Vec<SystemId> },
    ResourceConflict { resource: ResourceId, first: AccessMode, second: AccessMode },
    OwnerThreadOnly { system: SystemId },
    StageSeparation { earlier_stage: usize, later_stage: usize, caused_by: Vec<SystemId> },
}
pub struct PairDiagnostic {
    pub first: SystemId,
    pub second: SystemId,
    pub reasons: Vec<BlockReason>,
}
pub fn describe_context(context: ExecutionContext) -> &'static str;

// boundary.rs
pub enum AccessViolation {
    UnknownSystem(SystemId),
    WrongContext { system: SystemId, required: ExecutionContext, attempted: ExecutionContext },
    WrongOwnerThread { system: SystemId },
    Undeclared { system: SystemId, resource: ResourceId, attempt: AccessMode },
    ModeMismatch {
        system: SystemId,
        resource: ResourceId,
        declared: AccessMode,
        attempt: AccessMode,
    },
}
pub struct UsageReport {
    pub system: SystemId,
    pub observed: Vec<(ResourceId, AccessMode)>,
    pub declared_but_unused: Vec<ResourceId>,
}
impl UsageReport { pub fn all_declared_used(&self) -> bool; }

pub struct OwnerToken { /* private; !Send/!Sync */ }
impl OwnerToken {
    pub fn new() -> Self;
    pub fn is_current_thread(&self) -> bool;
}
impl Default for OwnerToken { fn default() -> Self; }

pub struct AccessScope<'g> { /* private; не Clone */ }
impl<'g> AccessScope<'g> {
    pub fn begin(system: SystemId, graph: &'g DependencyGraph) -> Result<Self, AccessViolation>;
    pub fn system(&self) -> SystemId;
    pub fn graph(&self) -> &'g DependencyGraph;
    pub fn graph_id(&self) -> u64;
    pub fn is_valid_for(&self, graph: &DependencyGraph) -> bool;
    pub fn read(&mut self, resource: ResourceId) -> Result<(), AccessViolation>;
    pub fn write(&mut self, resource: ResourceId) -> Result<(), AccessViolation>;
    pub fn finish(self) -> UsageReport;
}

pub struct OwnerScope<'g> { /* private; !Send/!Sync */ }
impl<'g> OwnerScope<'g> {
    pub fn begin(
        system: SystemId,
        graph: &'g DependencyGraph,
        token: &'g OwnerToken,
    ) -> Result<Self, AccessViolation>;
    pub fn system(&self) -> SystemId;
    pub fn token(&self) -> &OwnerToken;
    pub fn graph_id(&self) -> u64;
    pub fn is_valid_for(&self, graph: &DependencyGraph) -> bool;
    pub fn read(&mut self, resource: ResourceId) -> Result<(), AccessViolation>;
    pub fn write(&mut self, resource: ResourceId) -> Result<(), AccessViolation>;
    pub fn finish(self) -> UsageReport;
}
```

Все типы реализуют `Debug`; `GraphError` и `AccessViolation` реализуют `std::error::Error`.
Алгебраические типы и структуры деклараций сериализуемости не требуют и зависимости от
внешних crates не имеют.

## Необходимые действия интегратора

1. **Agent 01 (Resource Architecture):** сопоставить типизированные ресурсы со стабильными
   `ResourceId` и отдать `&[ResourceDecl]`. Нумерация должна быть фиксированной между
   сборками; при смене ID меняется и план.
2. **Agent 05 / 04 (Multi-Rate Runtime, Adaptive Scheduler):** после выбора частот
   подсистем сформировать `&[SystemDecl]` и один раз построить граф через `GraphCache`.
   Передавать один и тот же срез деклараций на тик: его перестановка вызовет перестройку.
   Граф не знает про TPS: для разных частотных групп нужно строить отдельные графы из
   соответствующих подмножеств деклараций, не создавая копий игрового состояния.
3. **Agent 03 (Worker Pool):** брать в работу только `Stage::systems()` этапов с
   `context() == Worker` и `is_parallel()`. Owner-этапы исполнять на потоке-владельце.
   Каждый результат должен быть помечен `SystemId`.
4. **Авторитетное применение:** накладывать подготовленные результаты строго в
   `Stage::commit_order()`, никогда в порядке завершения потоков. Для последовательного
   режима достаточно пройти `ExecutionPlan::sequential_order()` на owner-потоке.
5. **Границы доступа:** обернуть каждую систему в `AccessScope` или `OwnerScope` и направлять
   все реальные чтения/записи через `read`/`write`. `OwnerToken` создаётся один раз на
   потоке-владельце и хранится только там; CLR/плагины — только `OwnerScope` с этим токеном.
   Проверка — дополнительная; типизированные заимствования ресурсов обязательны.
6. Если подсистема может работать с подмножеством ресурсов, декларировать именно его:
   лишняя `Write`-декларация безопасно снизит параллелизм, но не вызовет гонку.
7. При появлении требования к нестандартному порядку добавить `depends_on`, а не полагаться
   на разрешение конфликта по ID.
8. Подключать crate к production-пути только после общей проверки безопасности взаимодействия
   с Resource Architecture и Worker Pool. В этом коммите подключения нет.

## Результаты реально выполненных тестов

Команды выполнялись в назначенном worktree с отдельным target и лимитом потоков:

```powershell
$env:CARGO_TARGET_DIR = 'D:\SLRusted-round2\02-dependencies\.cargo-target-agent02'
$env:CARGO_BUILD_JOBS = '2'
cargo fmt -p sl-dependencies
cargo test -p sl-dependencies
cargo clippy -p sl-dependencies --all-targets -- -D warnings
```

- `cargo test -p sl-dependencies`: **29 passed, 0 failed** (26 integration + 3 генеративных),
  doc-tests 0 failed (3 генеративных теста).
- `cargo clippy -p sl-dependencies --all-targets -- -D warnings`: **`Finished` без warning**.
- `cargo fmt -p sl-dependencies`: без изменений после финального прогона.
- Покрытые сценарии: независимые чтения, чтение одного ресурса двумя системами,
  конфликт `Write+Write`, конфликт `Read+Write`, транзитивные зависимости и путь цикла,
  приоритет явного порядка над ID-разрешением конфликта, owner-thread системы (включая две
  независимые в одном последовательном этапе), детерминированность плана и commit order при
  перестановке деклараций, точный `GraphCache` hit (включая `invalidate` и сохранение старого
  графа при ошибке сборки), ошибочные декларации (8 видов), проверки границы доступа,
  косвенная сериализация через третью систему, корректность последовательного порядка,
  пустой граф, системы без ресурсов, `transitive_dependents`, привязка scope к графу,
  owner-token, генеративные графы 1–1000 систем с перестановками и циклами.

Не выполнялись: полная сборка workspace, бенчмарки, сетевые/клиентские тесты, запуск сервера
или игры. Отдельный target-каталог локальный и в коммит не попал.

## Известные ограничения и риски

- Граф не гарантирует безопасность памяти сам по себе. Он не заменяет типизированные
  заимствования, непересекающиеся ресурсы или подготовленные данные.
- Граница доступа учитывает только вызовы, которые интегратор направил через scope. Прямой
  CLR-доступ к миру обойти эту проверку может; поэтому CLR остаётся на owner-потоке.
- При конфликте без явной зависимости используется возрастание `SystemId`. Если это не
  совпадает с игровым порядком, нужна явная декларация `depends_on`; ошибка интегратора здесь
  не определяется графом автоматически.
- Жадная группировка может разнести две независимые системы по разным этапам из-за третьей
  системы; это не гонка. Причина видна в `BlockReason::StageSeparation`.
- `parallelism_report()` и `block_reasons()` — диагностика, не для горячего тика: в худшем
  случае стоимость близка к кубической из-за поиска пути для каждой пары.
- `GraphCache` сравнивает декларации, а не семантику объектов, и только в порядке срезов.
  Если тип или владелец ресурса изменился без смены ID/декларации, интегратор обязан вызвать
  `invalidate()`; перестановка деклараций перестраивает граф, но план остаётся тем же.
- Owner-этап последователен по конструкции; ускорение за счёт параллельного CLR не предоставляется.
- Измерения производительности не запускались: подготовлен только воспроизводимый harness
  `cargo run --release -p sl-dependencies --example plan_benchmark -- --all`. Компонент ещё не
  подключён к production-пути, поэтому выигрыш в TPS не заявлен.
- Клиентская совместимость не проверялась; сетевой протокол не изменялся.
- SHA самого отчётного коммита не может быть записан внутрь этого же коммита: изменение файла
  изменило бы SHA. Ниже указан SHA коммита реализации; SHA финального HEAD можно получить
  через `git rev-parse HEAD`.

## Итоговый SHA коммита

- Реализация и тесты: `4b36066a2ae99420edd842abf0f6305baef4f108`
  (`Add resource dependency graph crate`).
- Финальный HEAD после коммита отчёта выводится командой `git rev-parse HEAD`; он сообщён
  в итоговом ответе агента и не вставлен сюда намеренно, чтобы не создавать ложный SHA.
