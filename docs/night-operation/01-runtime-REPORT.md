# 01-runtime: отчёт по оптимизации рантайма (Round 2.5)

## Статус

Изменения реализованы и закоммичены локально. **Ускорение не заявлено**: во время работы
одновременно выполнялись другие агенты, поэтому эксклюзивные тайминги не проводились.
Цель прохода — снизить накладные расходы без изменения игровой логики, физики, сети и порядка
коммитов.

- Ветка: `night/01-runtime-opt`
- Базовый SHA: `103520a5b217072f5c304801994ccc02b63dd9d6`
- SHA коммита реализации: `b348d95e4bc5b24bc7e7ecfcf463b8847207b1f3`
- Push/merge/rebase: не выполнялись.

## Файлы и поведение

### `crates/sl-worker-pool/src/runtime.rs`

- `take_permit()` теперь возвращает `ExecutionGuard` и под одной блокировкой состояния записывает
  `running`, `running_by_group`, `busy_workers` и `worker_busy`. Раньше permit и busy-счётчик
  обновлялись двумя отдельными захватами блокировки.
- Удалены per-job `Signal`, `Mutex` и `Condvar` для scoped-заданий. Введено
  `SubmissionCompletion::{Handle, Barrier}`: join-дескриптор по-прежнему использует сигнал, а
  `Scope` использует один общий `ScopeFinish`.
- Permit освобождается до публикации завершения и до сброса scoped-барьера. Порядок
  «in-flight не должен быть виден после завершения» сохранён.
- Внутренний inline-путь и sequential fallback используют тот же guard, что и рабочий путь.
- Добавлены unit-тесты на единовременный учёт permit/busy и на то, что scoped-барьер считает
  завершения без per-job сигналов.

### `crates/sl-scheduler/src/engine.rs`

- Буферы completions (`accepted`, `seen ids`) хранятся в `AdaptiveScheduler` и переиспользуются
  между окнами; содержимое очищается, ёмкость не перевыделяется.
- Если в очереди нет зависимостей, пропускается рекурсивный обход приоритетной инверсии и его
  временные `HashSet`/`HashMap`. Полный обход сохраняется для очередей с зависимостями.
- Порядок сортировки, диагностика, бюджетные решения и владение task id не изменены.
- Добавлен unit-тест, сравнивающий быстрый путь с полным обходом на заданиях без зависимостей.

### `crates/sl-scheduler/tests/policy_engine.rs`

- Добавлен тест, что переиспользуемые буферы не протекают id между окнами: повторная отправка
  completion с тем же id после нового admitting обновляет cost model.

### `crates/slrusted/src/tick_runtime.rs`

- `parallel_physics_queries()` и `parallel_motor_sweeps()` читают `pool.total_workers()` вместо
  полного snapshot'а `pool.handle().stats()`. Число потоков пула неизменно, поэтому решение о
  параллельном dispatch'е не меняется.

### `crates/sl-worker-pool/benches/runtime.rs`

- Добавлен воспроизводимый harness `scoped_batch` для 1/2/4/8 рабочих и `sequential_fallback`
  для sequential runtime. Оба используют один и тот же scope API и borrowed owner memory.
- **Не запускался как timed benchmark** во время параллельной деятельности других агентов.

## Сохранённые контракты

- Bounded queues, submit policies и отказ переполненной очереди — без изменений.
- Шutdown/drain, работа после panic, вложенные scope/join, владение потоком и owner-thread
  мутации — покрыты существующими тестами и не изменены.
- Детерминированный commit и порядок `Decision::admissions` — без изменений.
- Сетевой порядок и SLForge synchronous contracts не затрагивались.
- Один управляемый CPU budget: scheduler по-прежнему единственный владелец бюджетных решений.
- Обязательная симуляция не пропускается; новых opt-in путей не добавлено.

## Проверки

Все команды запускались через `tools/run-locked.ps1` с
`-TargetDirectory D:/SLRusted-night/shared-target -BuildJobs 2`.

### Успешно

1. `cargo fmt --all -- --check` — после финальных правок: без diff.
2. `cargo check --workspace --all-targets` — компиляция прошла; на этом прогоне были warnings
   `unused variable: accepted` в новом bench harness, они исправлены до коммита.
3. `cargo test -p sl-worker-pool -p sl-scheduler` — все тесты прошли:
   - `sl-scheduler` unit: 20 passed, 0 failed;
   - `policy_engine.rs`: 20 passed, 0 failed;
   - `simulation.rs`: 4 passed, 0 failed;
   - `sl-worker-pool` unit: 10 passed, 0 failed;
   - `audit.rs`: 20 passed, 0 failed;
   - `pool.rs`: 15 passed, 0 failed;
   - doctests: 3 passed, 0 failed.
4. `cargo clippy -p sl-worker-pool -p sl-scheduler -p slrusted --all-targets -- -D warnings`
   — без предупреждений.

### Не прошло / не завершено

1. `cargo clippy --workspace --all-targets -- -D warnings` — ошибка **вне области изменения**:
   `crates/sl-game/src/doors.rs:3119` не инициализирует новые поля `pry_anim_duration` и
   `pry_block_mask` в `DoorData`. Файлы `sl-game`/`sl-proto` в этом worktree не изменялись.
2. `cargo test --workspace` — два прогона остановились на
   `sl_game::scp127::scp127_owner_death_resets_the_record` (паника `the reset stats RPC` в
   `crates/sl-game/tests/scp127.rs:536`) в feature-unified конфигурации workspace. Отдельно
   `cargo test -p sl-game --test scp127` проходит: 13 passed, 0 failed. Это не зависит от
   изменённых crates.
3. `cargo build --release -p slrusted` — попытка завершилась по таймауту ожидания внешнего
   build lock от другого агента, не по ошибке компиляции. Scoped `clippy`/`test` компилируют
   `slrusted` успешно.

## Доказательства и интерпретация

- Ранее в `docs/round-2-5/RESULTS.md` зафиксированы накладные расходы на worker packing и
  отсутствие доказанного ускорения. Здесь устранены конкретные источники расходования (два
  захвата state lock, per-job synchronization objects, полный stats snapshot и лишний обход
  зависимостей), но **измеренного прироста нет**.
- Для проверки владельцу: после окончания параллельной деятельности запустить
  `./tools/run-locked.ps1 -Executable cargo -CommandArguments @('bench','-p','sl-worker-pool','--bench','runtime','--offline') -TargetDirectory D:/SLRusted-night/shared-target -BuildJobs 2`
  и сравнить строки `scoped_batch` с `sequential_scope`/`submit_wait`.
- Проверки в этом отчёте не запускали официальный клиент и реальный публичный сервер.

## Риски

- Увеличение числа полей в `AdaptiveScheduler`: два scratch-буфера живут всё время жизни
  планировщика. Это осознанный trade-off ради отсутствия аллокаций на каждом окне.
- Быстрый путь inheritance зависит от точного условия `depends_on.is_empty()`. Тест сравнивает
  его с полным обходом; при добавлении новых правил приоритета нужно обновить и тест.
- Новый bench harness использует `AtomicUsize`, что добавляет собственную конкуренцию и не
  измеряет только стоимость barrier. Он подходит для относительного сравнения scoped/sequential
  путей, но не является микробенчмарком одной операции.

## Блокеры и зависимости

- Для полностью зелёного `cargo clippy --workspace --all-targets` нужен отдельный фикс в
  `sl-game` (синхронизация `DoorData` с актуальной схемой).
- Для полностью зелёного `cargo test --workspace` нужно разобраться с feature-unified
  `scp127_owner_death_resets_the_record`; это задача gameplay-владельца.
- Для финального release build нужно дождаться освобождения общего build lock.

## Следующие шаги

1. Дождаться эксклюзивного доступа к `D:/SLRusted-night/shared-target` и выполнить
   `cargo build --release -p slrusted` и `cargo test --workspace` через lock.
2. Запустить новый bench harness и решить, оставлять ли изменения при отсутствии измеримого
   эффекта.
3. Передать смежные баги (`DoorData`, SCP-127) соответствующим владельцам; в этом worktree
   не трогать.

## Предлагаемые обновления общих документов (не применялись)

- `README.md`: в разделе runtime можно отметить, что scoped batch использует общий barrier без
  per-job сигналов, а планировщик переиспользует scratch-буферы completions.
- `PLAN.md`: отметить текущий этап как «оптимизация hot-path выполнена, требуется эксклюзивный
  benchmark и зелёный workspace-clippy/test после смежных фиксов».
