# Round 2 / агент 03 — общий вычислительный пул

## Статус

**`READY_FOR_INTEGRATION`** — как изолированный, опциональный backend. Крейт `sl-worker-pool`
готов к явному подключению другими агентами; он **не включён** в сервер, игровой цикл, сеть,
Rapier или production-путь и не создаёт второй пул потоков. Ранее найденные дефекты исправлены,
регрессионные и property-тесты добавлены. Полный отчёт аудита —
[`03-worker-pool-audit.md`](03-worker-pool-audit.md).

База аудита: `43c0491d6ee7d2880a393aec6b9da0cb9288d497`. Итоговый коммит — HEAD ветки
`arch/round2-03-worker-pool`; push, merge и rebase не выполнялись. Официальный клиент не
запускался; `data/`, декомпилированный код, ключи Central Server и артефакты оракула не
изменялись. Экстракторы не правились, регенерация `data/world` не требуется.

Контракты агента 10 (`D:\SLRusted-round2\10-slforge`, HEAD
`d4425ad3fdf85bf76bdaf066176c8c03ca7fc9da`) изучены только read-only, без ожидания его
самоаудита. Расширение объёма задачи — только документирование стыковки; реализация агента 10
не изменялась.

## Что реализовано

- Постоянный пул из фиксированного числа долгоживущих потоков. `Runtime::new` создаёт их один
  раз; `set_active_workers` только меняет бюджет выполнения и паркует/будит потоки.
- Work stealing через `crossbeam-deque`: вложенные задачи попадают в деки рабочего, внешние — в
  ограниченные injection-очереди по `(GroupId, Lane)`. `Steal::Empty` и `Steal::Retry` различаются
  и учитываются; `Retry` не превращает idle-поток в горячий spinner.
- Два лимита перегрузки: `queue_capacity` по числу задач и `queue_byte_budget` по сумме
  `TaskSpec::estimated_bytes`. Счётчики используют `saturating_add`/`saturating_sub`; задача больше
  бюджета отклоняется до постановки в очередь. `0` означает только task-count контракт.
- `SubmitPolicy`: `Reject`, `Block` и `RunInline`. `Block` внутри рабочего сначала помогает
  очереди в ограниченном окне и возвращает явный reject, если прогресс структурно невозможен;
  внешний отправитель паркуется на condvar. `RunInline` выполняет задачу на потоке отправителя.
- Бюджеты групп: `shares` задаёт взвешенную справедливость, `max_in_flight` — предел
  одновременно выполняемых задач. Бюджет меняется на ходу; уже запущенные задачи не отменяются.
- Вложенные задачи: `JoinHandle::wait` внутри рабочего помогает выполнять доступную работу.
  Общий граф `waiter -> target` выявляет как self-wait, так и цикл `A → B → A` между разными
  потоками.Self-зависимость `depends_on` отклоняется при отправке.
- `Scope` с заимствованными данными: `Scope: !Send + !Sync`, замыкание не может вынести
  заимствование из скоупа (проверено `compile_fail`-doctests). Все принятые задачи дренируются
  при возврате и при unwind вызывающего кода.
- Последовательный fallback: `Runtime::sequential()` создаёт ноль потоков и выполняет задачи
  inline в порядке отправки; используется для сравнения результатов.
- Shutdown: запрет новых отправок, дренаж принятых задач, идемпотентность, снятие нулевого
  бюджета рабочих. Permit и busy-счётчик освобождаются RAII-guard на всех путях, включая панику.
  Permit снимается **до** публикации `Signal`, поэтому завершённый `JoinHandle` не показывает
  `tasks_in_flight > 0`.
- Телеметрия разделяет `workers_active` (занятые OS-потоки, включая assist) и `tasks_in_flight`
  (число permits). Добавлены `failed_steals`, `inline_executions`, `nested_tasks`, `queued_bytes`,
  `queue_byte_budget`, `shutdown`.
- Опциональный `rayon-bridge`: циклы Rayon отправляются как долгоживущие задачи в тот же пул.
  Всегда остаётся минимум один свободный worker; повторное подключение той же группы получает
  `GroupAlreadyAttached`; `pool()` возвращает `Option`. Worker-задачи используют
  `SubmitPolicy::Reject`. Это точка подготовки для Rapier, не production-подключение.

## Изменённые файлы

| Файл | Изменение |
|---|---|
| `crates/sl-worker-pool/Cargo.toml` | Новый `[[bench]] name = "runtime" harness = false`. |
| `crates/sl-worker-pool/src/config.rs` | `queue_byte_budget`, точное описание `Block`, SAFETY-комментарии к FFI affinity. |
| `crates/sl-worker-pool/src/metadata.rs` | `TaskSpec::estimated_bytes`, `Display for TaskId`. |
| `crates/sl-worker-pool/src/runtime.rs` | Byte-бюджет, wait-граф, диагностика циклов, Block-assist, запрет send-зависимости, исправление порядка permit/signal, разделённые gauge, bridge-резервация. |
| `crates/sl-worker-pool/src/telemetry.rs` | Новые поля и счётчики `RuntimeStats`. |
| `crates/sl-worker-pool/src/bridge.rs` | Резервирование свободного worker, duplicate-group diagnostic, `pool() -> Option`, `Reject` для worker loops. |
| `crates/sl-worker-pool/src/lib.rs` | Уточнённый progress contract, два `compile_fail`-doctest. |
| `crates/sl-worker-pool/tests/audit.rs` | 19 аудиторских тестов (20 с `rayon-bridge`) с watchdog и воспроизводимым LCG. |
| `crates/sl-worker-pool/benches/runtime.rs` | Новый dependency-free wall-clock harness. |
| `README.md`, `PLAN.md` | Статус аудита и ограничения. |
| `docs/round-2/03-worker-pool-audit.md` | Полный отчёт аудита. |

Корневой `Cargo.toml` не меняется: workspace уже подхватывает `crates/*`.

## Инварианты и безопасность

1. **Один авторитетный мир.** Пул не хранит `Session`, `World`, живые игровые ссылки и сетевые
   объекты. Он принимает только `Send + 'static` замыкания над снимками и возвращает значения;
   владелец применяет их на своём потоке. `Mutex<Session>` и второй рантайм не вводятся.
2. **Один раунд владения.** Задачи, результаты и CLR-колбэки не смешиваются: worker не вызывает
   managed code и не держит raw pointer в `Session`. Это совпадает с контрактами агента 10.
3. **Фиксированный набор потоков.** Число OS-потоков задаётся при создании; динамический бюджет
   только включает/выключает взятие новых задач.
4. **Lifetimes.** `Scope` — `!Send + !Sync`; единственный lifetime-erasing `unsafe` в
   `Scope::spawn_with` имеет развёрнутый SAFETY-комментарий для всех путей завершения. Два FFI
   unsafe-блока в affinity-detection документированы. Новых unsafe-обходов архитектуры нет.
5. **Прогресс.** Wait-граф и thread-local `task_stack` дают явный `CyclicWait` вместо зависания.
   `depends_on` на самого себя — `SubmitError::CyclicDependency`. Декларации `reads`/`writes`
   pool **не** планирует; граф зависимостей остаётся ответственностью владельца.
6. **Graceful shutdown.** `shutdown` и `Drop` запрещают новые задачи и дренируют принятые; вызов
   изнутри рабочего не ждёт сам себя; нулевой бюджет снимается.
7. **Валидация.** Конфигурация проверяется до создания потоков. Паника задачи перехватывается и
   возвращается через `JoinHandle`/`ScopeError`, не убивая рабочий.

## Точные публичные интерфейсы

### Создание и конфигурация

```rust
pub const MAX_WORKERS: usize;
pub const DEFAULT_QUEUE_CAPACITY: usize;
pub const DEFAULT_MAX_NESTING: usize;

pub enum ExecutionMode { Sequential, Parallel }
pub enum SubmitPolicy { Reject, Block, RunInline }

pub struct RuntimeConfig { /* pub(crate) поля, только билдеры */ }
impl RuntimeConfig {
    pub fn default() -> Self;
    pub fn sequential() -> Self;
    pub fn with_workers(self, workers: usize) -> Self;
    pub fn with_reserve_threads(self, reserve: usize) -> Self;
    pub fn with_queue_capacity(self, capacity: usize) -> Self;
    pub fn with_queue_byte_budget(self, bytes: usize) -> Self;
    pub fn with_max_nesting(self, depth: usize) -> Self;
    pub fn with_submit_policy(self, policy: SubmitPolicy) -> Self;
    pub fn with_park_timeout(self, timeout: Duration) -> Self;
    pub fn with_thread_name(self, name: impl Into<String>) -> Self;
    pub fn resolved_workers(&self) -> usize;
    pub fn validate(&self) -> Result<(), ConfigError>;
}

pub fn recommended_workers(reserve_threads: usize) -> usize;
pub fn affinity_cpu_count() -> Option<usize>;
pub fn cgroup_cpu_limit() -> Option<usize>;
pub fn cgroup_cpuset_count() -> Option<usize>;
```

Значения по умолчанию: `Parallel`, автоопределение числа рабочих, `reserve_threads = 2`,
`queue_capacity = 4096`, `queue_byte_budget = 0`, `max_nesting = 8`, `SubmitPolicy::Reject`,
`park_timeout = 25 мс`, `thread_name = "slr-worker"`.

### Пул, отправка и скоупы

```rust
impl Runtime {
    pub fn new(config: RuntimeConfig) -> Result<Self, RuntimeError>;
    pub fn sequential() -> Result<Self, RuntimeError>;
    pub fn handle(&self) -> RuntimeHandle;
}
impl Deref for Runtime { type Target = RuntimeHandle; }

impl RuntimeHandle {
    pub fn current() -> Option<Self>;
    pub fn spawn<F, T>(&self, job: F) -> Result<JoinHandle<T>, SubmitError>
        where F: FnOnce() -> T + Send + 'static, T: Send + 'static;
    pub fn spawn_with<F, T>(&self, spec: TaskSpec, job: F) -> Result<JoinHandle<T>, SubmitError>
        where F: FnOnce() -> T + Send + 'static, T: Send + 'static;
    pub fn spawn_with_policy<F, T>(
        &self, spec: TaskSpec, policy: SubmitPolicy, job: F,
    ) -> Result<JoinHandle<T>, SubmitError>
        where F: FnOnce() -> T + Send + 'static, T: Send + 'static;
    pub fn scope<'scope, F, R>(&'scope self, f: F) -> Result<R, ScopeError>
        where F: FnOnce(&Scope<'scope>) -> R;
}

impl<'scope> Scope<'scope> {
    pub fn spawn<F>(&self, job: F) -> Result<(), SubmitError>
        where F: FnOnce() + Send + 'scope;
    pub fn spawn_with<F>(&self, spec: TaskSpec, job: F) -> Result<(), SubmitError>
        where F: FnOnce() + Send + 'scope;
}

impl<T: Send + 'static> JoinHandle<T> {
    pub fn wait(self) -> Result<T, TaskFailure>;
    pub fn is_done(&self) -> bool;
    pub fn task_id(&self) -> TaskId;
}
```

### Метаданные, бюджеты и управление

```rust
pub struct GroupId(pub u16);       // MANDATORY, OPTIONAL, PHYSICS, REPLICATION
pub enum Lane { Mandatory, Optional }
pub struct ResourceId(pub u64);
#[derive(Default)] pub struct TaskId(pub u64);
pub struct TaskSpec {
    pub group: GroupId,
    pub lane: Lane,
    pub reads: Vec<ResourceId>,
    pub writes: Vec<ResourceId>,
    pub depends_on: Vec<TaskId>,
    pub estimated_bytes: usize,
}
pub struct GroupBudget { pub shares: u32, pub max_in_flight: usize }
impl GroupBudget {
    pub const PAUSED: Self;
    pub const fn new(shares: u32) -> Self;
    pub const fn with_in_flight(shares: u32, max_in_flight: usize) -> Self;
}
pub const fn default_group_budget(group: GroupId) -> GroupBudget;

impl RuntimeHandle {
    pub fn set_active_workers(&self, active: usize) -> Result<(), SubmitError>;
    pub fn set_group_budget(&self, group: GroupId, budget: GroupBudget) -> Result<(), SubmitError>;
    pub fn group_budget(&self, group: GroupId) -> GroupBudget;
    pub fn stats(&self) -> RuntimeStats;
    pub fn total_workers(&self) -> usize;
    pub fn is_sequential(&self) -> bool;
    pub fn shutdown(&self) -> Result<(), SubmitError>;
}
```

`RuntimeStats`: `workers_total`, `workers_active`, `workers_parked`, `active_worker_budget`,
`tasks_in_flight`, `tasks_submitted`, `tasks_executed`, `tasks_failed`, `tasks_rejected`,
`overloads`, `steals`, `failed_steals`, `inline_executions`, `nested_tasks`, `queue_depth`,
`queued_bytes`, `queue_byte_budget`, `queue_wait_ns_total`, `execution_ns_total`,
`worker_idle_ns_total`, `shutdown`.

### Ошибки

```rust
pub enum RuntimeError { Config(ConfigError), Thread { index, message } }
pub enum ConfigError { TooManyWorkers { .. }, ZeroQueueCapacity, ZeroNestingLimit, ZeroParkTimeout }
pub enum SubmitError {
    Shutdown, QueueFull, ByteBudget, BudgetExhausted, NestingLimit(usize),
    CyclicDependency(TaskId), PayloadTooLarge { estimated: usize, budget: usize }, SequentialMode,
}
pub enum TaskFailure { Panic(String), CyclicWait(TaskId), MissingResult }
pub enum ScopeError { Shutdown, TaskPanic(String) }
```

### Rayon-мост (только с `rayon-bridge`)

```rust
impl RayonBridge {
    pub fn attach(runtime: &RuntimeHandle, group: GroupId, workers: usize)
        -> Result<Self, BridgeError>;
    pub fn pool(&self) -> Option<Arc<rayon::ThreadPool>>;
    pub fn install<F, R>(&self, job: F) -> R where F: FnOnce() -> R + Send, R: Send;
}
pub enum BridgeError {
    ZeroWorkers, TooManyWorkers { .. }, NoSpareWorker { available: usize },
    SequentialRuntime, GroupAlreadyAttached(GroupId), Submit(SubmitError), Build(String),
}
```

## Интеграционные контракты

1. **Dependency Graph → Scheduler → Worker Pool.** Граф задаёт допустимый порядок и конфликты,
   Scheduler — бюджет/admission, пул выполняет только уже разрешённые задачи. Пул не строит DAG
   и не выводит порядок из `reads`/`writes`/`depends_on`.
2. **Resource Architecture.** `ResourceGate`, `CommandQueue`, `BackgroundResults` агента 10
   owner-affine (`!Send`/`!Sync`); worker-замыкание не может их захватить. Worker получает только
   owned snapshot, не live-reference и не CLR-callback. `BackgroundTaskSink`
   агента 10 ещё не реализован; пул не должен имитировать его без owner-thread completion path.
3. **Multi-Rate и Commit.** Готовность задач задаётся внешним шедулером; owner проверяет результаты
   и применяет их строго по `Stage::commit_order()` / `Admission.sequence`, а не по completion
   order. `JoinHandle::wait` — только синхронизация, не commit.
4. **SLForge.** `BeforeDamage` остаётся синхронным modifies/cancel event; Game API доступен только
   в `DispatchPhase::OwnerCommand`. Worker-задачи не вызывают managed code.
5. **Типовые точки входа.** `QueryExecutor::map_indexed<T, F>(&self, count: usize, work: F)
   -> Vec<(usize, T)> where T: Send, F: Fn(usize) -> T + Sync + Send` и
   `EntityStateExecutor::build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize`
   остаются на стороне владельца; пул может выполнять только их чистые `Send`-части с возвратом
   результатов во владеющий поток.
6. **Rapier/Rayon.** Мост опционален. Перед подключением надо убедиться в точном API текущей
   версии `sl-physics`; в этом раунде Rapier не подключался. `RayonBridge` нужно dropping до
   `runtime.shutdown()`.

## Результаты проверок

Команды выполнялись через `tools/run-locked.ps1` с отдельным target
`D:\SLRusted-round2\03-worker-pool\target-agent03` и `BuildJobs = 2`. Полный workspace повторно
не запускался.

| Проверка | Результат |
|---|---|
| `cargo fmt --all` | PASS, форматирование применено |
| `cargo check -p sl-worker-pool --all-targets --offline` | PASS, без предупреждений |
| `cargo test -p sl-worker-pool --test audit --offline` | 19 passed, 0 failed |
| `cargo test -p sl-worker-pool --test pool --offline` | 15 passed, 0 failed |
| `cargo test -p sl-worker-pool --doc --offline` | 3 passed (1 обычный + 2 `compile_fail`), 0 failed |
| `cargo test -p sl-worker-pool --all-targets --offline` | 5 unit + 19 audit + 15 pool, 0 failed; bench smoke |
| `cargo test -p sl-worker-pool --all-targets --all-features --offline` | 5 unit + 20 audit + 16 pool, 0 failed; bench smoke |
| `cargo clippy -p sl-worker-pool --all-targets --offline -- -D warnings` | PASS, без предупреждений |
| `cargo clippy -p sl-worker-pool --all-targets --all-features --offline -- -D warnings` | PASS, без предупреждений |
| `cargo bench -p sl-worker-pool --bench runtime --offline` | PASS, локальный wall-clock smoke |

Аудиторские тесты покрывают worker counts `1, 2, 4, 6, 8, 12`, вложенные join, `max_in_flight`,
self-wait, self-dependency, цикл между worker, scope с заимствованиями, drop handle, shutdown из
worker, дренаж после shutdown, нулевой активный бюджет, Block-assist, byte budget и насыщение
`usize::MAX`, разделённые gauge, парковку, Rayon-мост, 32 цикла создания/drop, unwind вокруг scope,
детерминированный mixed stress и эквивалентность sequential/parallel. Каждый тест имеет watchdog.

Бенчмарх собирается и запускается; он измеряет только `Instant`-время и throughput. Один локальный
прогон release: `submit_wait` 2048 задач — 2.33 мс на 1 worker и 11.35 мс на 8 workers;
`sequential_wait` — 1.05 мс; `nested_joins` 256 parents — 1.30 мс на 1 worker. Это смоук-замеры
на одном хосте, не вывод о масштабируемости. CPU time, аллокации и клиентские замеры не
собирались.

## Ограничения и риски

- Пул не проверяет конфликты `reads`/`writes` и не строит DAG. Порядок и взаимное исключение —
  ответственность владельца графа; completion order не является commit order.
- Нет отмены задач, таймаутов и вытесняющей приоритетной планировки. Долгая задача задерживает
  shutdown до своего завершения.
- `Block` внутри worker помогает только в ограниченном окне; при структурно безвыходной очереди
  отправка отклоняется. `RunInline` выполняет код на потоке отправителя и требует явного opt-in.
- Число потоков фиксируется; автоопределение консервативно. Привязки к ядрам и NUMA нет.
- `submit_wait` в бенчмарке показывает ухудшение на 8 workers на этом хосте; причина не
  исследовалась, бенчмарк не является обоснованием production-настроек.
- Rayon-мост не подключён к Rapier и не проверен реальной игровой нагрузкой. Он оставляет один
  свободный worker и не заменяет owner-thread commit path.
- Клиентская приёмка и замеры на реальном сервере не проводились. Это не claim о выигрыше
  производительности.
- `data/`, декомпилированный код, ключи Central Server и дампы оракула не добавлялись.
