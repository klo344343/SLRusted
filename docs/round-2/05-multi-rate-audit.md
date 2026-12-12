# 05 — Multi-Rate Runtime: Deep Audit (Round 2)

- Ветка: `arch/round2-05-multi-rate`
- База: `acfaab6` (код), `b65b783` (документация)
- Статус: **READY_FOR_INTEGRATION** как изолированный, opt-in «движок решений».
  **НЕ готово** к включению в production по умолчанию: нет golden-trace/oracle-сравнения и
  проверки реальным клиентом 14.2.9. Experimental runtime по-прежнему не подключён к
  `slrusted`/`Session`/игровым механикам.
- Клиент не запускался. Comparative-бенчмарки не запускались во время активных сборок других
  агентов; подготовлен воспроизводимый harness.

## 1. Что попало под аудит

Исследовались `crates/sl-multirate/src/{lib,time,clock,deadlines,timeline}.rs`,
`crates/sl-multirate/tests/{virtual_clock,accuracy,property}.rs`, пример
`examples/multirate_bench.rs`, документация `docs/round-2/05-multi-rate.md`, а также реальные
источники времени в SLRusted (`crates/sl-game`, `crates/slrusted`, `crates/sl-physics`,
`crates/sl-net`, `crates/sl-auth`) и ванильная DLL 14.2.9.

Ванильные факты получены из `C:\Users\Finor\Desktop\dll_in_the_plugins\Assembly-CSharp_publicized.dll`
с декомпиляцией во временную папку `C:\Users\Finor\AppData\Local\Temp\opencode\sl1429-ilspy`.
Путь из `AGENTS.md` (`D:/SteamLibrary/.../Assembly-CSharp.dll`) в этой среде отсутствует.
Декомпилированный C# в репозиторий не копировался.

## 2. Найденные дефекты и исправления

Все перечисленные дефекты подтверждены минимальной воспроизводимой последовательностью и
покрыты регрессионным тестом.

| # | Дефект | Последствие | Исправление | Регрессия |
|---:|---|---|---|---|
| 1 | simulation-часы регистрировались с якорем `wall_now` вместо `simulation_now` | При `Scale::IDLE` часы не тикали ~100 с wall-времени | `Timeline::register` берёт `domain_now(schedule.domain())` | `simulation_clocks_are_anchored_on_simulation_time` |
| 2 | `DeadlineQueue::poll` останавливался на первом не-дозревшем таймере другого домена | Готовый wall-таймер блокировался simulation-таймером с будущим deadline | Отдельные `BTreeMap` для Wall/Simulation, опрос каждого домена независимо | `cross_domain_timers_do_not_block_each_other`, `future_events_do_not_block_ready_events` |
| 3 | `next_deadline()` считал новую частоту на старой сетке | Возвращал прошедший дедлайн; дублирование шага | `next_deadline_at(now)`: при pending rate и пустом backlog — новая сетка от текущего времени, иначе активная | `next_deadline_never_reports_a_stale_pending_grid` |
| 4 | `DueReason::FixedStep.step` сбрасывался при смене частоты | Потребители, использующие step как seq, видели повтор | Шаг сетки и монотонный `total_ticks` разделены | `rate_changes_keep_step_numbers_monotonic` |
| 5 | `resync()` молча терял backlog | Потеря 59 шагов не была видна в метриках | Добавлен `dropped_steps`; `missed_deadlines` не удваивается | `explicit_resync_accounts_for_discarded_steps`, `explicit_resync_accounts_for_discarded_steps` в unit |
| 6 | Смена `Scale` применялась ретроактивно ко всей последней дельте | Интервал до переключения умножался на новый масштаб | `set_scale_at(scale, wall_when)` разбивает дельту | `scale_changes_inside_a_delta_do_not_rewrite_the_past` |
| 7 | Legacy-гейт не переустанавливался при смене tickrate | Вход в idle давал тик через старый интервал | `set_rate_at(rate, now)` + `Schedule::Always` (`tickrate == -1`) | `legacy_rate_change_rearms_the_gate_at_the_call_time`, `always_schedule_reproduces_a_tickrate_minus_one_gate` |
| 8 | Рестарт раунда не чистил event/timer очереди | Таймеры прошлого раунда срабатывали в новом | `reset_round()` очищает обе очереди и ре-якорит все часы | `round_reset_clears_events_and_timers_from_the_previous_round` |
| 9 | Head-of-line block в `EventQueue::drain` | Готовое событие ждало будущее событие в той же очереди | Сканирование пропускает не-дозревшие события, сохраняя FIFO готовых | `future_events_do_not_block_ready_events` |
| 10 | `u64`-последовательности насыщались | коллизии ключей таймеров, перезапись чужих таймеров | `order_seq`/`event_seq`/timer seq → `u128` | `thousand_event_systems_keep_unique_sequences_and_single_timer_fires` |
| 11 | `elapsed * hz` насыщал `u128` на огромных timestamp | Ложное «всё уже должно» и взрыв backlog | Сравнение `elapsed >= ceil(step*1e9/hz)`; `due_steps` считает секунды отдельно | `absurd_timestamps_saturate_without_panicking` |
| 12 | `push_event()` back-date'ил событие до `advance()` | Событие оказывалось раньше реально случившихся шагов | `push_event_at(system, payload, arrival)` | `explicit_event_arrival_is_not_back_dated` |
| 13 | Переполнение ordinary-очереди могло потерять обязательное событие | Потребитель не знал об отказе | Отдельная mandatory-очередь; при переполнении `QueueError`, событие остаётся у producer | `mandatory_event_is_not_lost_when_the_ordinary_queue_is_full` |
| 14 | Нет разделения метрик перегрузки | Нельзя отличить отложенные шаги от выполненных | `deferred_steps`, `dropped_steps`, `catch_up_steps`, `total/max_scheduling_delay_ns`, `execution_time_ns`, `simulation_lag_ns`, `frequency_changes` | `long_overload_never_discards_deferred_steps` |

Отдельно исправлено accounting `deferred_steps`: счётчик описывает **приращения** backlog,
поэтому при catch-up, доставляющем шаги из прошлых опросов, backlog падает, а накопленный
счётчик — нет. Инвариант «delivered + backlog == идеальное число дедлайнов» сохраняется;
`deferred_steps` находится в диапазоне `[backlog, backlog + delivered]`.

## 3. Точность времени

### 3.1 Независимый эталон

Эталон в `tests/accuracy.rs` не использует production-помощники:
`reference_deadline_ns(step, hz) = ceil(step × 1e9 / hz)` на `u128`.
Production использует ту же формулу как `deadline_offset`, но с проверкой
`elapsed >= deadline_offset(tick+1)` вместо насыщающего умножения.

### 3.2 Результаты

| Интервал | Частоты | Результат |
|---|---|---|
| 1 ч | 10, 20, 30, 60, 64, 100, 128, 144, 160, 200, 255 Гц | Все дедлайны совпадают с эталоном; шагов ровно `3600 × hz`; backlog 0 |
| 24 ч | те же 11 частот | Первый дедлайн = `ceil(1e9/hz)`, backlog = `86400×hz − 1` при `catch_up=1`, потерь нет |
| 168 ч | те же 11 частот | idem для `604800×hz`; абсолютная формула проверена дополнительно на step `604800×255` и `u64::MAX/2` |

Дробные интервалы: 144 Гц имеет период 6 944 444.444 нс; 1000 опросов по 1 мс дают ровно 144
шага с эталонными дедлайнами — хвост не накапливается. Одинаковые timestamp и нулевые delta не
создают дубликатов. Большой скачок (600 с) при `catch_up=1` выдаёт по одному шагу за опрос, не
растит ёмкость `Vec` и сохраняет монотонные номера шагов.

### 3.3 Смена частоты и игровое время

- `set_rate` для `Fixed` откладывает новую частоту до полного погашения backlog; после установки
  сетка якортся на **текущем времени домена**. Старые шаги не выбрасываются, новые не выдаются
  в прошлом.
- `set_rate_at` для `Legacy` переустанавливает гейт с момента вызова (соответствует
  `IdleMode::set_active` → `next_gameplay_tick = Time.time`).
- Property-тест на 1000 случайных смен частоты подтверждает: `simulation_now == wall` при
  `Scale::ONE` — смена частоты исполнения **не меняет** скорость игрового времени.
- `frequency_changes` фиксирует факты переходов отдельно от метрик точности.

## 4. Перегрузка и catch-up

Модель: backlog — счётчик на точной сетке, а не очередь. `CatchUp::max_steps` ограничивает число
шагов за один опрос; неп выданные шаги остаются в счётчике и выдаются позже. Память не растёт,
скрытого изменения simulation time нет.

| Длительность перегрузки | Поведение |
|---|---|
| 100 мс | При 60 Гц ~6 дедлайнов; часть выдаётся в лимите, остаток — в backlog. `late_deliveries`/`missed_deadlines` показывают опоздание |
| 1 с | 60 дедлайнов, при `max_steps=1` 59 в backlog; последующие 59 опросов погашают его без потерь |
| 10 с | 600 дедлайнов; backlog растёт линейно, но остаётся одним числом `u64` |
| Несколько минут и дольше | Backlog продолжает расти (`u64`, насыщение при `u64::MAX`). Это **не** spiral of death: дополнительные шаги не создают новые дедлайны в этом же crate, а бюджет опроса ограничен. Spiral возможен только если реальная стоимость шага выше бюджета — тогда решение принимает адаптивный планировщик (агент 04), сокращая quota, но не отбрасывая шаги |

Контракт при физической невозможности догнать:

1. Шаги не выбрасываются тихо.
2. Перегрузка наблюдаема через `backlog`, `deferred_steps`, `missed_deadlines`,
   `total_scheduling_delay_ns`, `max_scheduling_delay_ns`, `execution_time_ns`.
3. `resync`/`reset_round` — единственный разрешённый способ сбросить backlog, только на границе
   раунда; сброшенные шаги попадают в `dropped_steps`.
4. Mandatory-события и таймеры не деградируют: отдельная очередь, `QueueError` вместо потери.
5. Одна перегруженная fixed-система не блокирует другие: каждая имеет собственный clock и бюджет;
   event/timer очереди разделены по доменам.

## 5. Wall time и simulation time

Обозначения: **W** — wall/real (`Instant`, `Stopwatch`, `NetworkTime` как часы, не зависящие от
`Time.timeScale`), **S** — scaled game time (`Time.time`, `Time.deltaTime`, `simulation_now`),
**F** — выделенный fixed step (Unity `FixedUpdate`/`fixedDeltaTime`, аккумулятор Rapier,
явный auth-цикл 0.02 с), **M** — смесь источников.

| Система | Ваниль 14.2.9 | SLRusted | Источник |
|---|---|---|---|
| Гранаты / SCP-018 | W (`NetworkTime.time`) + W `Stopwatch` для cooking | W (`now`) | `TimeGrenade.cs:61-72`, `Scp018Physics.cs:64,119,183`, `ThrowableItem.cs:57-59,137,159-161`; `sl-game/src/grenades/mod.rs:357-384,542-548,662-717`, `scp018.rs:174-306` |
| Физическая симуляция | F, вход масштабируется idle | F, аккумулятор, макс. 4 шага, вход `simulation_dt` | `IdleMode.cs:95,155`; `sl-physics/src/dynamics.rs:182-183,243-244,1079-1110`, `session.rs:1158-1174` |
| Кулдауны оружия | M: rate limiter S, backtrack/queue W | W (`now`) | `FullAutoRateLimiter.cs:13-39`, `AutomaticActionModule.cs:102,250`; `inventory.rs:2748-2759`, `firearms/automatic.rs:842-862` |
| Способности SCP | W (`AbilityCooldown`/`NetworkTime.time`) | W (`now`) | `AbilityCooldown.cs:12-49`, `Scp173BlinkTimer.cs:45,100,135`; `subroutines.rs:71-108`, `scp173.rs:344-359` |
| Регенерация HP / AHP / Hume | M: накопление S, гейты W | M: AHP/HP S, пауза Hume W | `RegenerationProcess.cs:29-35`, `AhpStat.cs:184-199`, `HumeShieldStat.cs:73-105`, `DynamicHumeShieldController.cs:89,165`; `damage.rs:930-941`, `medicines.rs:151-215`, `hume_shield.rs:80-168` |
| Игровые эффекты | M: базовый таймер S, Strangled W | S (`simulation_now`) | `StatusEffectBase.cs:231-236`, `TickingEffectBase.cs:20-28`, `Strangled.cs:84,93`; `effects.rs:1169-1205,1238-1265` |
| Двери | S (`Time.deltaTime`) | S (`simulation_dt`) | `BasicDoor.cs:146-156`, `DoorVariant.cs:378-380`; `main.rs:3515`, `doors.rs:2457-2536` |
| Лифты | W (`Stopwatch`) | W/network `now` | `ElevatorChamber.cs:67,287,425-430,508-558`; `session.rs:1632-1639`, `elevators.rs:562-653` |
| Боеголовка | W (`NetworkTime.time`) | W (`now`) | `AlphaWarheadController.cs:151,276,290,295,369`; `warhead.rs:548-657`, `session/warhead.rs:161-167` |
| Дезамимация LCZ | M: фазы W, kill/effects S | M: фазы `now`, cooldown `simulation_dt`, эффект `simulation_now` | `DecontaminationController.cs:96,321,390,410`; `decontamination.rs:164-198,239-299`, `session/decontamination.rs:88-107` |
| Подкрепления | S (`WaveTimer` на `Time.time`) | **W** (`now`) — расхождение с ванилью | `WaveTimer.cs:32,60,109,127`; `respawn.rs:502-572`, `session.rs:4422-4458` |
| CASSIE | W (`NetworkTime.time`) | W (`now`) | `CassieAnnouncementDispatcher.cs:120-169`; `cassie.rs:314-373`, `session.rs:3556-3572` |
| Сетевые таймауты | W: `Stopwatch`/`DateTime` в LiteNetLib; preauth `fixedUnscaledDeltaTime` | W: `Instant` | `LiteNetManager.cs:437-448`, `LiteNetPeer.cs:919-932`, `CustomNetworkManager.cs:157-169,212-223`; `litenet/src/host.rs:984-1044`, `sl-auth/src/preauth.rs:326-371` |
| Аутентификация | F (`Time.fixedDeltaTime`, 0.02 с) | F: 0.02 с от wall `now`, не замедляется idle | `PlayerAuthenticationManager.cs:186-203`; `main.rs:3497-3500`, `auth.rs:42-45,230-270` |
| Idle Mode | W detection; `timeScale=0.01`, `fixedDeltaTime*=0.01` | detection `Instant`; simulation ×0.01; `now` не замедляется | `IdleMode.cs:93-95,110-120,137-157`; `idle.rs:11-38,88-92,113-130,167-199`, `main.rs:3384-3390` |

Важно для интеграции: подкрепления и игровая аутентификация в SLRusted используют wall-часы,
тогда как в ванили они масштабируются `Time.timeScale`. Это **существующее** расхождение, не
вызванное multi-rate; данный аудит его не менял. UNKNOWN: реализация `NetworkTime` отсутствует в
доступном дампе — класс не найден, известны только использования и сгенерированный сериализатор
`localTime` (`Mirror/GeneratedNetworkCode.cs:281-300`). Тип источника выведен из способа
использования (не зависит от `timeScale`), точная реализация не проверена.

## 6. Смена частоты исполнения

Проверенные переходы включены в property-тесты со случайными последовательностями; отдельные
регрессионные тесты покрывают 60→128, 128→255, 255→30→60 и многократные переключения.

| Ситуация | Гарантия |
|---|---|
| 60 → 128 при пустом backlog | Новая сетка от текущего времени домена; старый шаг не повторяется |
| 128 → 255 | То же; `frequency_changes += 1` |
| 255 → 30 | То же; длительность механик не меняется, т.к. `SimulationTime` независим |
| 30 → 60, многократные переключения | Property-тест: `step` строго монотонен, дедлайны не идут назад |
| Смена при backlog | New rate откладывается до погашения; `next_deadline()` показывает активную сетку, а не «прошлую» pending |
| Ожидающие события | Переносятся в новых сетках; их `arrival` не переписывается |
| Активные таймеры | Each timer сохраняет исходный `(deadline, domain)` и срабатывает один раз; смена частоты не удаляет их |

## 7. Event-driven системы

- Ёмкость очередей фиксирована; переполнение возвращает `QueueError`, producer обязан повторить.
- Повторная установка таймера по тому же `TimerId` заменяет запись, отмена удаляет; дублей нет.
- Несколько событий с одинаковым deadline/upstream упорядочиваются по `(insertion, system)`.
- Детерминизм подтверждён запуском одной и той же property-последовательности дважды: результат
  `Vec<Due>` побайтово совпадает.
- События, создающие события, не имеют специального «немедленного» пути — новое событие получает
  arrival текущего домена и доставляется в следующем `advance`; бесконечные цепочки таким образом
  ограничены одним опросом на событие.
- Рестарт раунда: `reset_round()` очищает события и таймеры, ре-якорит часы, сохраняя wall/sim
  время running.
- Ошибка/отмена задачи: crate не исполняет задачи; `QueueError` и `TimelineError` возвращаются
  вызывающему, состояние не мутируется частично (event не принят → остаётся у producer).
- Mandatory-событие не теряется при заполненной ordinary-очереди: отдельная lane, приоритетная
  выдача, явный отказ при переполнении и счётчик `rejected_mandatory_events`.

## 8. Property и длительные виртуальные тесты

`tests/property.rs` (детерминированный Xorshift64, без внешних зависимостей):

1. 2000 случайных delta + случайные смены частоты на 8 системах → шаги строго монотонны,
   дедлайны не идут назад.
2. 1000 случайных смен частоты → `simulation_now == wall` при `Scale::ONE`.
3. 500 опросов со смешанными wall/simulation часами, IDLE↔ONE, событиями и таймерами →
   повторяемый результат.
4. 600 опросов перегрузки на 255 Гц → `delivered + backlog == ожидаемые дедлайны`,
   `dropped_steps == 0`, метрики execution time.
5. 1000 event-систем, 100 опросов → уникальные `event_seq`, таймеры не срабатывают дважды.

Длительные тесты используют виртуальное время, реальные часы не ожидаются. 1/24/168 ч описаны в
§3.2. Диапазон систем 1..1000 покрыт и в property-тесте, и в benchmark harness.

## 9. Производительность

Harness: `crates/sl-multirate/examples/multirate_bench.rs`, запуск:

```sh
$env:CARGO_TARGET_DIR='C:\Users\Finor\AppData\Local\Temp\slrusted-05-audit-target'
$env:CARGO_BUILD_JOBS='2'
cargo run --release -p sl-multirate --example multirate_bench
```

Что измеряет: готовность систем (1/10/100/1000), опрос 1024 таймеров, рост backlog после 300 с
при `max_steps=1`, сбор метрик 1000 систем. Горячий путь не выделяет памяти под backlog: `Vec<Due>`
переиспользуется вызывающим; `out.capacity()` стабилен при скачках. Дедлайны — `u128` без
аллокаций; сортировка только новых записей. Стоимость сбора метрик — iter+reading `f64` полей.

`cargo check -p sl-multirate --examples` прошёл. Сами comparative-замеры **не выполнены**
(`NOT_MEASURED`): во время аудита активно работали сборки других агентов, запускать параллельные
release-бенчмарки нельзя. Harness готов к запуску интегратором.

## 10. Интеграционный контракт

| Агент / слой | Что отдаёт | Что consuming от 05 | Владение и поток |
|---|---|---|---|
| 01 Resource Architecture | `ResourceGroup`, `ResourceOwner`, `ResourceDeclaration`, `LifecycleEvent.generation`, `SessionViews` disjoint `&mut` | `reset_round()` на `RoundRestarted`/`Shutdown`; generation используется владельцем, не clock | `Session` владеет ресурсами и состоянием; 05 — только расписание |
| 02 Dependency Graph | `SystemId(u32)`, `SystemDecl`, `transitive_dependents()`, `Stage`, `OwnerToken` | mapping `sl_multirate::SystemId(u16)` → graph ID; граф строится по подмножествам частот | Граф декларативный; поток не меняется |
| 03 Worker Pool | `RuntimeHandle::{spawn_with,set_group_budget,stats}`, `GroupId`, `RuntimeStats` | `Due` как описание работы; `due.order_time`/`order_seq` как ключ задачи | Worker'ы получают immutable snapshot; мутации применяет.owner поток |
| 04 Adaptive Scheduler | `Decision{admissions,deferrals,worker_quota,budget_fraction,mode}`, mandatory/no-drop | `ClockMetrics` как вход health; quota сокращает число задач, но не отбрасывает шаги | Решения, не исполнение; commit по `sequence` |
| 09 Adaptive Physics | `PhysicsRate::{Stable,Hz30,Hz60,Hz128}`, safety override на CCD/kinematic/movers | `Fixed { domain: Simulation, rate: 1/fixed_step, catch_up: 4 }`; частота меняется только через `set_rate` | Safety override → `Stable/Sequential`; `data.dynamics.fixed_step` не трогаем |
| Runtime Monitor | отдельного crate нет | `ClockMetrics` + `sl-metrics`/`sl-profiling`; номенклатура `slrusted_<probe>_seconds`, `*_total`, gauge | Metric registry disabled by default; включать в конфиге |

Перевод `u128 ns` → `u64 µs` планировщика агента 04 — обязанность интегратора, с явным
насыщением/проверкой диапазона; в 05 конверсии нет.

### Stale vs fresh

| Потребитель | Допустимо использовать последнее завершённое состояние | Требуется свежий результат |
|---|---|---|
| PhysicsWorld / colliders / hitboxes | — | Всегда; кэш привязывать к `physics_generation`, пересчитывать после barrier |
| Zone cache | Да, только до movement/door invalidate | После mover/door invalidate |
| Effect ticks | Сохранять порядок `(conn,count)` | Deadline эффекта из `order_time`, не из `sim_time` |
| Replication | Snapshot B7 фиксируется до gameplay | Mandatory net/auth/damage/door/replication не деградируют |
| Adaptive physics | Intermediate poses только с safety override | CCD/kinematic/moving chamber → Stable/Sequential |

### Метрики 05 (контракт)

- `target_hz`, `actual_hz` — цель и средняя скорость за интервал с `reset_metrics`.
- `missed_deadlines` — дедлайны, не выданные в опросе их появления.
- `late_deliveries`, `total_scheduling_delay_ns`, `max_scheduling_delay_ns` — задержка выдачи.
- `backlog`, `deferred_steps` — текущие и накопленные отложенные шаги.
- `catch_up_steps` — шаги сверх первого за опрос.
- `dropped_steps`, `resyncs` — только явные сбросы на границе раунда.
- `execution_time_ns` — время исполнения, сообщённое интегратором через `record_execution`.
- `simulation_lag_ns` — `wall − simulation` для simulation-часов.
- `frequency_changes` — число применённых смен частоты.

## 11. Проверки

Команды выполнялись с отдельным `CARGO_TARGET_DIR='C:\Users\Finor\AppData\Local\Temp\slrusted-05-audit-target'`
и `CARGO_BUILD_JOBS='2'`:

```sh
cargo fmt -p sl-multirate
cargo fmt -p sl-multirate -- --check
cargo test -p sl-multirate
cargo clippy -p sl-multirate --all-targets -- -D warnings
cargo check -p sl-multirate --examples
git diff --check
```

Результаты:

| Проверка | Результат |
|---|---|
| unit (`src/lib.rs`) | 18 passed |
| `tests/accuracy.rs` | 6 passed |
| `tests/property.rs` | 5 passed |
| `tests/virtual_clock.rs` | 20 passed |
| Doc-tests | 0, успешно |
| `cargo clippy -p sl-multirate --all-targets -- -D warnings` | без предупреждений |
| `cargo fmt --check` | чисто |
| `git diff --check` | чисто |
| `cargo check --examples` | успешно |
| Клиент / oracle / golden trace | не запускались |
| Comparative benchmark | `NOT_MEASURED` |

## 12. Ограничения

1. Crate не подключён к production; никакая новая частота в `slrusted` не применяется.
2. Нет golden-trace comparisons с текущим циклом и oracle-дампами ванили — до этого experimental
   режим не должен становиться default.
3. `NetworkTime` в доступной DLL не найден; класс «W» для него выведен из использования.
4. Расхождения SLRusted с ванилью по подкреплениям и auth существовали до аудита и не исправлялись.
5. `actual_hz` — среднее с creation/reset, не скользящее окно; для дашбордов интегратор должен
   завести окно в `sl-metrics`.
6. `Rate` допускает до 1000 Гц только как границу арифметики; 255 Гц — исследовательское значение.
7. Linux-сборка не проверялась (используется только `std::time`).
8. Benchmark harness компилируется, но численные результаты не получены.

## 13. Итог

**READY_FOR_INTEGRATION** — как изолированный, opt-in decision engine с полным набором
регрессионных и property-тестов и описанным контрактом. Интеграция должна идти через
`Schedule::Legacy` + golden-trace diff и только затем переводить отдельные системы на `Fixed`,
`Always` или `EventDriven`. Переход в production по умолчанию **не разрешён** до клиентской и
oracle-проверки.

См. также [`05-multi-rate.md`](05-multi-rate.md) для описания самой реализации.
