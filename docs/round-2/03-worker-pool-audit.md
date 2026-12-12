# Аудит Round 2 / агент 03 — `sl-worker-pool`

## Итог

**`READY_FOR_INTEGRATION`** — крейт готов как изолированный opt-in backend с описанными
контрактами. Он **не** включается в production-путь по умолчанию, не подключает Rapier, не
заменяет владеющий поток и не даёт оснований заявлять о выигрыше производительности до
клиентской приёмки.

- Ветка: `arch/round2-03-worker-pool`.
- База аудита: `43c0491d6ee7d2880a393aec6b9da0cb9288d497`.
- Итоговый коммит — HEAD ветки; push, merge и rebase не выполнялись.
- Официальный клиент не запускался.
- `data/`, экстракторы, декомпилированный код, ключи Central Server и дампы оракула не
  изменялись; регенерация `data/world` не требуется.
- Контракты агента 10 изучены read-only по
  `D:\SLRusted-round2\10-slforge\docs\round-2\10-slforge.md` (HEAD
  `d4425ad3fdf85bf76bdaf066176c8c03ca7fc9da`), без ожидания завершения его самоаудита.
  Объём задачи не расширялся: заимствованы только правила стыковки.

## Метод

Аудит прошёл по слоям: публичные контракты и lifetimes → планировщик и admission →
вложенность и wait-граф → бюджеты и телеметрия → shutdown/паника/drop → Rayon-мост →
property/stress → benchmark harness → интеграционные контракты. Все проверки выполнялись через
`tools/run-locked.ps1` с отдельным target `D:\SLRusted-round2\03-worker-pool\target-agent03` и
`BuildJobs = 2`, чтобы не конфликтовать с другими агентами. Полный workspace повторно не
запускался; до изменений он проходил Clippy без предупреждений.

Loom не подключался: вместо этого добавлены детерминированные многопоточные тесты с watchdog и
property-нагрузкой с воспроизводимым LCG. Новые unsafe-обходы архитектуры не вводились.

## Подтверждённые дефекты и пробелы

| # | Проблема | Причина | Исправление | Регрессия |
|---|---|---|---|---|
| 1 | Цикл `A → B → A` между вложенными задачами на разных worker не диагностировался | Wait-стек был thread-local; задача `B` могла assist на другом потоке | Общий граф `wait_edges` + `task_stack` в `Shared`, ребро снимается RAII `WaitGuard` на всех путях | `nested_wait_cycle_is_reported_across_workers` |
| 2 | Self-wait и `depends_on` на себя не имели явной ошибки | Проверка отсутствовала/покрывала не все пути | `TaskFailure::CyclicWait(TaskId)` и `SubmitError::CyclicDependency(TaskId)` | `self_wait_and_self_dependency_are_reported_explicitly` |
| 3 | После завершения `JoinHandle` `tasks_in_flight` мог быть равен 1 | `Signal::complete` вызывался до снятия `ExecutionGuard` | Permit снимается до публикации результата | `scope_drains_accepted_jobs_after_shutdown` |
| 4 | Байтового лимита очереди не было; переполнение accounting могло бы уйти в минус | Учитывалось только число задач | `TaskSpec::estimated_bytes`, `RuntimeConfig::queue_byte_budget`, `saturating_add/sub`, `PayloadTooLarge`, `ByteBudget` | `byte_budget_enforces_queued_estimates_without_underflow`, `saturated_byte_accounting_does_not_panic_or_wrap` |
| 5 | `Block` внутри рабочего при полной очереди мог ждать без прогресса | Политика только парковала отправителя | Ограниченный assist с явным reject при структурно невозможном прогрессе | `block_policy_assists_queued_work_instead_of_waiting_forever` |
| 6 | `set_active_workers(0)` превращал shutdown в бесконечное ожидание | Shutdown не снимал нулевой бюджет | `shutdown()` восстанавливает бюджет до `worker_count` | `zero_active_budget_is_lifted_by_shutdown` |
| 7 | Rayon-мост мог занять все worker и повторно подключить ту же группу | Не было резервации и duplicate-group диагностики | `reserve_bridge_workers`, минимум один свободный worker, `GroupAlreadyAttached`, `SubmitPolicy::Reject`, `pool() -> Option` | `rayon_bridge_rejects_duplicate_group_and_exposes_pool_option` |
| 8 | `workers_active` и `tasks_in_flight` были легко спутать | Один gauge не описывал assist | Разделены busy worker и permit count; добавлены `failed_steals`, `inline_executions`, `nested_tasks`, `queued_bytes`, `queue_byte_budget`, `shutdown` | `active_workers_and_in_flight_tasks_are_distinct_gauges` |
| 9 | Lifetime-гарантии `Scope` были только утверждены в прозе | Не было автоматической проверки | Два `compile_fail`-doctest: `Scope: !Send + !Sync` и невозможность вынести заимствование | `cargo test --doc` |
| 10 | `Steal::Retry` не различался с `Empty`, wakeup/starvation не были покрыты | Метрики и тесты отсутствовали | Отдельный счётчик `failed_steals`, парковка с `notify_all`, watchdog на всех аудиторских тестах | `idle_workers_park_and_wake_on_submission`, mixed stress |
| 11 | Unsafe-блоки affinity-detection не имели SAFETY-комментариев | код существовал до аудита | Добавлены SAFETY-инварианты для Linux/Windows FFI; transmute в `Scope::spawn_with` документирован на всех путях | статическая проверка + `cargo clippy -D warnings` |

## Покрытие аудита

### Вложенность, deadlock и политики

- `nested_joins_complete_for_all_worker_counts`: 1/2/4/6/8/12 worker, каждый родитель ждёт
  своих детей.
- `every_worker_can_join_its_own_child`: все worker одновременно занимают задачи и spawn детей,
  проверяя, что assist не парализует пул.
- `child_runs_inside_one_slot_group_while_parent_waits`: `max_in_flight = 1`,
  parent-пермит временно снимается через `SuspendedPermits`.
- `self_wait_and_self_dependency_are_reported_explicitly`: оба вида прямой циклической ошибки.
- `nested_wait_cycle_is_reported_across_workers`: цикл через два потока.
- `block_policy_assists_queued_work_instead_of_waiting_forever`,
  `reject_policy_reports_overload_without_losing_accepted_jobs` и `run_inline_policy_uses_the_submitting_thread`
  из исходного integration suite.

### Scope lifetimes, unsafe, drop и panic

- `nested_scope_from_a_worker_borrows_local_data`: заимствование локального массива внутри worker.
- `catch_unwind_around_a_scope_still_drains_jobs`: draining после unwind вызывающего.
- `dropping_a_join_handle_does_not_cancel_the_job`: drop handle ≠ cancel.
- `shutdown_from_a_worker_does_not_join_itself`: shutdown изнутри задачи не ждёт сам себя.
- `scope_drains_accepted_jobs_after_shutdown`: принятые scoped-задачи завершаются, gauge обнуляется.
- `compile_fail`-doctests фиксируют `!Send + !Sync` и невозможность escaping borrow.
- Единственный transmute в `runtime.rs` имеет SAFETY-комментарий с перечислением пяти путей
  завершения; FFI-unsafe в `config.rs` документирован.

### Work stealing, wakeups и starvation

- `work_is_stolen_across_worker_deques` из integration suite подтверждает реальные кражи.
- `idle_workers_park_and_wake_on_submission`: парковка и пробуждение через `notify_all`.
- `Steal::Retry` теперь учитывается как failed steal; после двух попыток idle worker паркуется, а
  assist-вызов делает `yield_now` вместо горячего цикла.
- `mixed_stress_preserves_runtime_invariants` меняет бюджеты групп и активных worker во время
  нагрузки, проверяя отсутствие зависаний и утечек permits.

### Бюджеты, byte budget и справедливость

- `with_queue_byte_budget`, `TaskSpec::estimated_bytes`, oversized payload reject, насыщение
  `usize::MAX`, нулевой бюджет как task-count-only контракт.
- `GroupBudget::PAUSED`, `with_in_flight`, смена бюджета на ходу, `max_in_flight = 1`.
- Weighted shares остаются credit-based; тесты подтверждают, что задачи не теряются и что
  pause/resume не отменяет запущенное.

### Динамический budget, shutdown и ошибки

- `set_active_workers(0..worker_count)` не создаёт потоки.
- `shutdown()` идемпотентен, снимает нулевой бюджет, запрещает новые submission и дренирует
  принятые задачи.
- `Drop` runtime вызывает тот же путь; `repeated_runtime_creation_does_not_leak_or_deadlock`
  делает 32 цикла.
- SubmitError/TaskFailure/ScopeError/check ошибки покрыты целевыми тестами.

### Rayon/Rapier

- `rayon_bridge_rejects_duplicate_group_and_exposes_pool_option` (feature `rayon-bridge`).
- Мост резервирует минимум один свободный worker, отклоняет повторное подключение группы,
  использует `SubmitPolicy::Reject` для worker loop и возвращает `Option` из `pool()`.
- **Rapier не подключён**, интеграция не объявляется завершённой; `set_thread_pool` не вызывался.

### Stress/property и watchdog

- `mixed_stress_preserves_runtime_invariants`: 5 seeds, по 4 submitter × 500 задач, planning panic
  каждая 61-я, вложенность до 2, параллельное изменение бюджетов, watchdog 60 с. Инварианты:
  `tasks_executed == tasks_submitted`, failures == planned panics, zero queue/in-flight после
  shutdown.
- `sequential_and_parallel_execution_are_equivalent`: 3 seeds × 256 задач с рекурсивными детьми;
  параллельный результат побайтно совпадает с последовательным.
- Весь `tests/audit.rs` использует один и тот же `Watchdog`: реальный deadlock аварийно завершает
  тестовый бинарник, а не висит.

### Benchmark harness

- `crates/sl-worker-pool/benches/runtime.rs`, `[[bench]] name = "runtime" harness = false`.
- Только std: `Instant` и `black_box`. CPU time, аллокации, scheduler trace и клиентские метрики
  **не собираются**.
- `cargo bench -p sl-worker-pool --bench runtime --offline` прошёл. Локальный smoke:
  `submit_wait` 2048 задач — 2.33 мс (1 worker) и 11.35 мс (8 workers), `sequential_wait` —
  1.05 мс, `nested_joins` 256 родителей — 1.30 мс (1 worker). Это не вывод о scale-up.

### Runtime monitor / telemetry

- Снимок берётся под одним state-lock; cumulative счётчики — relaxed atomics.
- Разделены `workers_active` и `tasks_in_flight`; добавлены failed steals, inline executions,
  nested tasks, queued bytes/budget и shutdown flag.
- Тесты читают gauge в момент заблокированного parent/child и после полного дренажа, фиксируя
  описанную выше гонку.

### Интеграционные контракты

1. Dependency Graph задаёт допустимый порядок, Scheduler — бюджет/admission, Worker Pool выполняет
   только разрешённые задачи. Пул не строит DAG.
2. Resource Architecture задаёт доступ к состоянию: `ResourceGate`, `CommandQueue`,
   `BackgroundResults` агента 10 owner-affine (`!Send`/`!Sync`) и не могут быть захвачены worker.
   `BackgroundTaskSink` ещё не реализован; пул не подменяет owner-thread completion.
3. Multi-Rate задаёт моменты готовности; owner проверяет и применяет результаты строго по
   `Stage::commit_order()` / `Admission.sequence`, не по completion order.
4. SLForge: CLR callbacks и живые game references в worker запрещены, `BeforeDamage` остаётся
   синхронным modify/cancel, Game API — только `DispatchPhase::OwnerCommand`.
5. `QueryExecutor::map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)> where T: Send,
   F: Fn(usize) -> T + Sync + Send` и `EntityStateExecutor::build_packed(&mut self, jobs: &mut
   [PackedStateJob<'_>]) -> usize` остаются на owner-стороне; пул получает только чистые `Send`-части.
6. Для циклических зависимостей, которые runtime не разрешает, есть явная диагностика:
   `CyclicWait`, `CyclicDependency`. Декларативные `reads`/`writes` не создают порядок; такой
   граф объявлен запрещённой конструкцией для вызывающего кода, а не "гарантией отсутствия deadlock".

## Реальные результаты проверок

| Команда | Результат |
|---|---|
| `cargo fmt --all` | PASS |
| `cargo check -p sl-worker-pool --all-targets --offline` | PASS, no warnings |
| `cargo test -p sl-worker-pool --test audit --offline` | 19 passed, 0 failed |
| `cargo test -p sl-worker-pool --test pool --offline` | 15 passed, 0 failed |
| `cargo test -p sl-worker-pool --doc --offline` | 3 passed (1 + 2 compile_fail), 0 failed |
| `cargo test -p sl-worker-pool --all-targets --offline` | 5 unit + 19 audit + 15 pool, 0 failed; bench smoke |
| `cargo test -p sl-worker-pool --all-targets --all-features --offline` | 5 unit + 20 audit + 16 pool, 0 failed; bench smoke |
| `cargo clippy -p sl-worker-pool --all-targets --offline -- -D warnings` | PASS, no warnings |
| `cargo clippy -p sl-worker-pool --all-targets --all-features --offline -- -D warnings` | PASS, no warnings |
| `cargo bench -p sl-worker-pool --bench runtime --offline` | PASS, smoke |

Базовые проверки до аудита: 5 unit + 15 integration, 1 doctest, all-features 5 + 16, Clippy без
предупреждений. После исправлений coverage вырос за счёт `tests/audit.rs` и compile-fail
doctests.

## Почему `READY_FOR_INTEGRATION`

- Все найденные дефекты имеют явные regression-тесты, и эти тесты проходят.
- Остальные ограничения либо являются осознанным контрактом (граф зависимостей и commit order
  принадлежат владельцу), либо явно помечены как нереализованные (Rapier production path,
  `BackgroundTaskSink`, CPU/alloc benchmark, client QA).
- Крейт остаётся opt-in и не меняет поведение сервера по умолчанию; подключение требует явного
  выбора вызывающего и соблюдения документированных правил владения.

## Что остаётся открытым

- Реальная производительность и конкуренция с сетевыми/CLR-потоками не измерены; bench — только
  локальный smoke.
- `BackgroundTaskSink` агента 10 не реализован; worker не должен вызывать CLR или хранить живые
  game references.
- Rapier не подключён; `rayon-bridge` — только preparation point.
- Нет отмены задач, таймаутов и вытесняющего scheduler; долгая задача задерживает shutdown.
- Клиентская приёмка не проводилась; этот аудит не заменяет её.
