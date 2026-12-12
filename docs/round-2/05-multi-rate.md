# 05 — Multi-Rate Runtime (Round 2)

- Ветка: `arch/round2-05-multi-rate`
- База: `8543b9b3852277b30321ed0a0b20803c8413e80c`
- Статус: **EXPERIMENTAL / NOT INTEGRATED**. Новый код не подключён к `slrusted`, `Session` и
  игровым механикам; production-путь по умолчанию остаётся прежним последовательным циклом.
- Клиент 14.2.9 не запускался. Полный критический аудит и список исправлений:
  [`05-multi-rate-audit.md`](05-multi-rate-audit.md).
- Воспроизводимый benchmark harness подготовлен (`examples/multirate_bench.rs`), но comparative
  замеры не запускались: во время аудита шли активные сборки других агентов.

## 1. Реализованные изменения

Добавлен самостоятельный crate `crates/sl-multirate` — «движок решений» о том, **когда**
подсистеме разрешено выполняться. Он не владеет игровым состоянием, не создаёт потоков и не
содержит `unsafe`. Владелец (`Session`/`World`) остаётся один; runtime лишь выдаёт упорядоченный
список `Due`, который владелец применяет на своём потоке.

Что есть:

1. `Timestamp`/`VirtualTime`/`WallTime`/`Monotonic<T>` — монотонная шкала в наносекундах;
   регресс времени отбрасывается. Управляемые виртуальные часы позволяют прогонять часы за секунды.
2. Две независимые шкалы: `ClockDomain::Wall` и `ClockDomain::Simulation`. `SimulationTime`
   считает `wall_delta × Scale` целочисленно; `Scale::IDLE = 1/100` повторяет коэффициент 0.01
   из `IdleMode` (`crates/sl-game/src/idle.rs:27-33`). Смена масштаба применяется на границе
   `advance`, а не в середине дельты.
3. `Rate` (1..=1000 Гц) и `SystemClock` с четырьмя режимами:
   - `Schedule::Fixed` — точная целочисленная сетка `anchor + ceil(step × 1e9 / hz)`,
     накопление времени и **ограниченное** число шагов за опрос (`CatchUp::max_steps`);
   - `Schedule::Legacy` — точная эмуляция прежнего гейта `next = now + Duration::from_secs_f64(1/hz)`,
     один шаг максимум, без догоняющего выполнения;
   - `Schedule::EventDriven` — не генерирует тики вообще, работает только от `push_event`;
   - `Schedule::Always` — один шаг на опрос, аналог `tickrate == -1` без временной сетки.
4. `DeadlineQueue` — одноразовые таймеры с ключом `TimerId`; повторная установка заменяет
   запись, отмена удаляет. Просроченные таймеры **не теряются** и срабатывают один раз,
   упорядоченные по `(deadline, insertion)`; фиксируется `late_ns`.
5. `EventQueue` — FIFO с фиксированной ёмкостью и отдельной приоритетной очередью mandatory.
   Переполнение — `QueueError`, а не молчаливое удаление: событие не принято и остаётся у producer
   для повтора. Принятое mandatory-событие выдаётся раньше обычных; будущие arrival не блокируют
   уже готовые события.
6. `Timeline::advance` — продвигает обе шкалы, опрашивает часы, события и таймеры, затем
   сортирует **только новые** записи по `(domain, deadline/arrival, sequence, system)`.
   Идентичные дедлайны разрешаются в порядке регистрации/вставки.
7. `ClockMetrics` разделяет пропущенные дедлайны (`missed_deadlines`), накопленные отложенные
   шаги (`deferred_steps`, `backlog`), реально выданные (`delivered_steps`, `catch_up_steps`),
   явно отброшенные на границе раунда (`dropped_steps`), задержку выдачи, время исполнения,
   отставание simulation от wall и число смен частоты.
8. Безопасная смена частоты: `Timeline::set_rate` только помечает новую частоту; она ставится
   после погашения backlog и якортся на текущем времени домена. `set_rate_at` переустанавливает
   legacy-гейт с момента вызова. `Timeline::resync`/`reset_round` — явный сброс только на границе
   раунда; отброшенные шаги учитываются отдельной метрикой `dropped_steps`.
9. `Schedule::Legacy` + `Scale::IDLE` сохраняют исходную семантику: тест сравнивает последовательность
   решений с эталонным гейтом, повторяющим `IdleMode::gameplay_due`.

Цели 60/128/255 Hz не заданы в конфиге и нигде не включаются: это только исследовательские
значения для будущих подсистем. «Ускорить сервер» за счёт отключения механик невозможно —
crate не знает о механиках и не отправляет сетевые сообщения.

## 2. Изменённые файлы

| Файл | Что |
|---|---|
| `crates/sl-multirate/Cargo.toml` | новый crate без зависимостей |
| `crates/sl-multirate/src/lib.rs` | публичные реэкспорты, `#![forbid(unsafe_code)]` |
| `crates/sl-multirate/src/time.rs` | `Timestamp`, `TimeSource`, `WallTime`, `VirtualTime`, `Monotonic`, `Scale`, `SimulationTime` + 4 модульных теста |
| `crates/sl-multirate/src/clock.rs` | `Rate`, `CatchUp`, `Schedule`, `SystemClock`, `Due`, `ClockMetrics` + 4 модульных теста |
| `crates/sl-multirate/src/deadlines.rs` | `EventQueue`, `DeadlineQueue`, `QueueError` + 2 модульных теста |
| `crates/sl-multirate/src/timeline.rs` | `Timeline`, `TimelineError`, `Advance` + 3 модульных теста |
| `crates/sl-multirate/tests/virtual_clock.rs` | 11 интеграционных тестов на виртуальном времени |
| `Cargo.lock` | добавлена запись `sl-multirate` |
| `README.md`, `PLAN.md` | короткая пометка: компонент изолирован и не подключён |
| `docs/round-2/05-multi-rate.md` | этот отчёт |

Файлы `crates/sl-game`, `crates/slrusted`, `crates/sl-net`, конфигурация и сетевой протокол
**не изменены**.

## 3. Архитектурные решения и инварианты

1. **Один authoritative мир.** Runtime не копирует состояние: `Due` содержит только идентификатор
   системы, время, порядковый номер и opaque payload (u64). Мутации делает владелец.
2. **Разделение владения и исполнения.** `Timeline` владеет только расписанием; системы не
   владеют часами друг друга и не имеют доступа к `Session`.
3. **Один поток-владелец.** crate не создаёт потоков. Worker pool из agent 03 получает
   только подготовленные вычисления; CLR/SLForge остаётся на потоке-владельце.
4. **Монотонность.** `Timeline::advance` игнорирует `wall_now <= self.wall`; `VirtualTime::set`
   отклоняет назад; `Monotonic<T>` страхует источник.
5. **Без drift.** Дедлайн шага `k` вычисляется как `anchor + ceil(k × 1e9 / hz)` из неизменного
   origin текущей сетки, а не как `prev_deadline + period`. Сравнение — целочисленное
   `elapsed × hz >= k × 1e9`. Часовая симуляция на 60 Hz даёт ровно 216 000 шагов, последний
   дедлайн ровно 3600 с.
6. **Backlog — счётчик, не очередь.** Ограничение `max_steps` не выбрасывает шаги: они остаются
   в `[anchor, tick]` и выдаются следующими опросами. Память не растёт; перегруз виден в
   `ClockMetrics::backlog`. При долгой перегрузке интегратор обязан либо увеличить бюджет, либо
   сделать явный `resync` на границе раунда; тихий сброс запрещён.
7. **Обязательные события не теряются.** Таймеры хранятся по `TimerId` (не более одного на id),
   события — в очереди с жёсткой ёмкостью и явной ошибкой `QueueError`. Оба типа выдаются даже
   при большом опоздании.
8. **Порядок.** Сортировка аналогов `sort_by_key`; одинаковые дедлайны идут по `sequence`
   (порядок регистрации), внутри одного `Due` домена. Разные домены не сравниваются напрямую —
   сначала `ClockDomain::rank()`.
9. **Смена частоты/масштаба** — только на границе обновления, при нулевом backlog. Это исключает
   «полушаг» со старой частотой и повторную выдачу граничного тика.
10. **Эквивалентность.** `Schedule::Legacy` повторяет арифметику текущего гейта; regression-тест
    прогоняет 5000 неравномерных интервалов и сравнивает решение и дедлайн с эталоном.

Ограничение по диапазону: `Rate` допускает 1000 Hz только как верхнюю границу арифметики; это не
рекомендация и не production-настройка.

## 4. Публичные интерфейсы

Точные сигнатуры (экспортируются из `sl_multirate`):

```rust
pub struct Timestamp;                     // from_nanos, from_duration, as_nanos, saturating_*
pub trait TimeSource { fn now(&self) -> Timestamp; }
pub struct WallTime;                      // TimeSource, Instant-origin
pub struct VirtualTime;                   // new, now, set -> bool, advance; TimeSource
pub struct Monotonic<T: TimeSource>;      // new, now -> Timestamp, into_inner
pub struct Scale;                         // ONE, IDLE (1/100), new(num, den) -> Option, scaled_nanos
pub struct SimulationTime;                // new, now, scale, set_scale, set_scale_at, advance

pub struct SystemId(u16);                 // new, get; TIMERS зарезервирован
pub enum ClockDomain { Wall, Simulation }
pub struct Rate;                          // new(u32) -> Option, hz, period_ns, legacy_period
pub struct CatchUp;                       // new(u16), max_steps
pub enum Schedule {
    Fixed { domain: ClockDomain, rate: Rate, catch_up: CatchUp },
    Legacy { domain: ClockDomain, rate: Rate },
    EventDriven { domain: ClockDomain },
    Always { domain: ClockDomain },
}
pub struct TimerId(u64);                  // new, get

pub enum DueReason {
    FixedStep { deadline: Timestamp, step: u64 },
    Event { event_seq: u128, payload: u64 },
    Timer { timer: TimerId, due: Timestamp, late_ns: u128 },
}
pub struct Due {
    pub system: SystemId,
    pub domain: ClockDomain,
    pub order_time: Timestamp,
    pub order_seq: u128,
    pub sim_time: Timestamp,              // сэмпл на момент выдачи
    pub reason: DueReason,
}
pub struct ClockMetrics {
    pub target_hz: f64,
    pub actual_hz: f64,                   // среднее с construction/reset, по шкале clock'а
    pub missed_deadlines: u64,            // дедлайны, не выданные в опросе их появления
    pub late_deliveries: u64,             // выданные шаги с опозданием > 0
    pub backlog: u64,                     // 현재 отложенные шаги
    pub deferred_steps: u64,              // накопленные приращения backlog
    pub resyncs: u64,
    pub dropped_steps: u64,               // явно отброшенные resync/reset_round
    pub delivered_steps: u64,
    pub catch_up_steps: u64,
    pub total_scheduling_delay_ns: u128,
    pub max_scheduling_delay_ns: u128,
    pub execution_time_ns: u128,
    pub simulation_lag_ns: u128,
    pub frequency_changes: u64,
}

pub struct Timeline;                      // new(start), with_limits(...)
impl Timeline {
    pub fn register(&mut self, id: SystemId, schedule: Schedule) -> Result<(), TimelineError>;
    pub fn set_rate(&mut self, id: SystemId, rate: Rate) -> Result<(), TimelineError>;
    pub fn set_rate_at(&mut self, id: SystemId, rate: Rate, wall_now: Timestamp) -> Result<(), TimelineError>;
    pub fn set_scale(&mut self, scale: Scale);
    pub fn set_scale_at(&mut self, scale: Scale, wall_when: Timestamp);
    pub fn schedule_timer(&mut self, id: TimerId, due: Timestamp, domain: ClockDomain) -> Result<(), TimelineError>;
    pub fn cancel_timer(&mut self, id: TimerId) -> bool;
    pub fn push_event(&mut self, system: SystemId, payload: u64) -> Result<(), TimelineError>;
    pub fn push_event_at(&mut self, system: SystemId, payload: u64, arrival: Timestamp) -> Result<(), TimelineError>;
    pub fn push_mandatory_event(&mut self, system: SystemId, payload: u64, arrival: Timestamp) -> Result<(), TimelineError>;
    pub fn advance(&mut self, wall_now: Timestamp, out: &mut Vec<Due>) -> Advance;
    pub fn resync(&mut self, id: SystemId) -> Option<()>;
    pub fn reset_round(&mut self);
    pub fn record_execution(&mut self, id: SystemId, elapsed: Duration) -> bool;
    pub fn with_timer_limit(self, max_timers_per_poll: usize) -> Self;
    pub fn clock(&self, id: SystemId) -> Option<&SystemClock>;
    pub fn metrics(&self, id: SystemId) -> Option<ClockMetrics>;
    pub fn reset_metrics(&mut self, id: SystemId) -> Option<()>;
    pub fn wall_now(&self) -> Timestamp;
    pub fn simulation_now(&self) -> Timestamp;
    pub fn pending_events(&self) -> usize;
    pub fn pending_timers(&self) -> usize;
}
```

`EventQueue`, `DeadlineQueue`, `Event`, `QueueError`, `Advance`, `TimelineError`, `ClockError`
также публичны. Ни один интерфейс других агентов не предполагается и не используется: пакет не
ссылается на `sl-runtime`, `sl-scheduler`, worker pool или Dependency Graph. Привязка делается
через `SystemId`/`payload`, которые эти агенты отображают на свои задачи.

## 5. Необходимые действия интегратора

Точки в текущем коде (строки от базового коммита):

| Точка | Что происходит сейчас | Интеграционное действие |
|---|---|---|
| `crates/slrusted/src/main.rs:2388`, `3854-3858` | `Instant::now()` в начале кадра и фиксированный `sleep(1ms / 20ms)` в конце | заменить `Instant` на `WallTime::now()` + `Monotonic`; `sleep` оставить подсказкой пробуждения, а не частотой системы |
| `main.rs:3390`, `idle.rs:27-33,166-181` | `SimulationClock` масштабирует dt; `gameplay_due` задаёт интервал | при `Scale::IDLE` держим `SimulationTime`; в режиме совместимости регистрируем `Schedule::Legacy` с `config.network.tickrate` |
| `main.rs:3497-3500`, `sl-game/src/auth.rs:43` | auth fixed step 0.02 с неограниченным catch-up | зарегистрировать clock `Fixed { domain: Wall, rate: 50, catch_up: ... }`; политику catch-up фиксировать отдельно, не «по умолчанию 255» |
| `main.rs:3363-3369`, `sl-net/src/world.rs:498,523` | `poll_send` до gameplay, `entity_states(_packed)` сериализует текущее состояние | завести replication clock (wall, `config.network.tickrate`, `catch_up=1`), выполнять send только по его `Due`; snapshot фиксируется на barriers |
| `main.rs:3568-3635`, `sl-game/src/session.rs:4721-4910` | gameplay и двухпроходная обработка дверей | dispatcher по `Due`: сначала prepare (players/doors), затем gameplay, затем flush; сохранить два прохода door changed |
| `sl-game/src/session.rs:4914-4953` | `distribute_positions` завязан на gameplay `tick` и `clamp(10,60)` | отдельный clock для позиций; оставить `send_rate`/дельты без изменений wire |
| `sl-physics/src/dynamics.rs:244,1082-1110`, `session.rs:1158` | Rapier accumulator и `MAX_STEPS_PER_UPDATE = 4` | clock `Fixed { domain: Simulation, rate: 1/fixed_step, catch_up: 4 }`; не менять `data.dynamics.fixed_step` |
| `sl-game/src/round.rs:75-84`, `effects.rs:1158-1175`, `doors.rs:2339-2415` | дедлайны сканируются полным проходом | перенести часть на `DeadlineQueue`, сохранив исходный порядок `sort_by_key(conn, count)` и net id |

Минимальный adapter (псевдокод, ещё не в репозитории):

```rust
let mut dues = Vec::<Due>::new();              // переиспользуемый scratch на потоке-владельце
let frame = timeline.advance(WallTime::now().now(), &mut dues);
for due in &dues {
    match due.system { /* ... */ }             // только здесь мутировать Session/World
}
dues.clear();
```

Порядок включения: сначала `--multi-rate-compat` (все системы `Legacy`, 60 Hz), golden-trace
дифф против текущего цикла, затем по одной системе переводить на `Fixed`/`EventDriven`. До
прохождения диффа experimental режим не должен становиться default.

## 6. Зависимость gameplay update от сетевой репликации: анализ и план

**Факт (SOURCE_ANALYSIS).** `poll_send` выполняется в `main.rs:3363-3369` **до** gameplay
(`main.rs:3568-3635`). `World::entity_states_packed` (`sl-net/src/world.rs:523-540`) через
`prepare_tick(now)` сериализует компоненты в момент send; мутации текущего gameplay-тика уходят
клиенту только на следующем send tick. При этом `Session::update_with_doors` сам пишет в
`MirrorServer` (`session.rs:4739-4753`: pending role/firearm/disarming/radio/armor) и позиции
(`session.rs:4928-4951`), то есть gameplay напрямую зависит от доступности send-канала и от
момента `poll_send`. Дополнительно `server.rs:596-600` квантует `last_send_time` и не догоняет
пропущенные tick — частота репликации сегодня «привязана» к частоте пробуждения цикла, хотя
логически это другой clock.

**План устранения (PROPOSAL, не реализовано):**

1. Завести отдельный wall clock репликации с rate `config.network.tickrate` и `catch_up = 1`.
   Gameplay получает собственный clock; частота пробуждения цикла (`POLL_INTERVAL`) остаётся
   только подсказкой sleep.
2. Ввести фазу `B7` (snapshot) перед gameplay: по `Due` репликации фиксируется генерация состояния
   `(net_id, observers, dirty, positions)`. `World::prepare_tick`/`ensure_packed` должны стать
   идемпотентными для одной генерации, чтобы повторный опрос не менял payload и dirty bits.
3. Запретить прямые `server.send_packed` внутри gameplay-шага. Вместо этого `Session` кладёт
   исходящие операции в ограниченный `Outbox` с ключом `(domain, deadline, sequence)`; drain
   происходит после всех `Due` текущего кадра, в порядке `sort_by_key`. Это убирает зависимость
   игрового шага от того, успел ли `poll_send` в этой итерации, не меняя порядок сообщений.
4. Вынести `distribute_positions` из-под gameplay `tick` в отдельный clock с сохранением
   `send_rate = 1 / clamp(10, 60)` и текущих дельт `sent` (wire-формат не трогается).
5. Ввод (FPC, voice, search, interaction) остаётся в фазе приёма и кладётся в `EventQueue`;
   применяется только в gameplay-фазе. Таймеры эффектов/CASSIE/round/door получают `DeadlineQueue`
   с сохранением исходного порядка выдачи.
6. Перед включением: golden-trace при одинаковом seed/config/входном потоке — sequence message
   id, channel, entity-state payload/dirty bits, `BeforeDamage`, order/health/role/kill, позиции,
   число шагов Rapier, порядок effect ticks. Любое расхождение — блокирующий признак, legacy
   остаётся default. Смену wire-протокола 14.2.9 не допускать.

## 7. Реально выполненные проверки

Команды выполнялись в этом worktree с отдельным `CARGO_TARGET_DIR` и `CARGO_BUILD_JOBS=2`:

```sh
$env:CARGO_TARGET_DIR='C:\Users\Finor\AppData\Local\Temp\slrusted-05-audit-target'
$env:CARGO_BUILD_JOBS='2'
cargo fmt -p sl-multirate
cargo test -p sl-multirate
cargo clippy -p sl-multirate --all-targets -- -D warnings
```

Результат:

- `cargo test -p sl-multirate` — **49 тестов прошли** (18 модульных, 6 accuracy, 5 property,
  20 integration), 0 провалов. Добавлены независимый эталон дедлайнов на 10–255 Гц, прогоны
  1/24/168 ч, property-тесты монотонности/детерминизма/перегрузки/1000 систем, регрессионы на
  все найденные при аудете дефекты.
- `cargo clippy -p sl-multirate --all-targets -- -D warnings` — **чисто**.
- `cargo fmt -p sl-multirate` — применён.
- Полный `cargo test --workspace` / `cargo clippy --workspace` **не запускались**: изменение
  изолировано, тяжёлые сборки других агентов не блокировались. Клиент и oracle не запускались.
  `cargo check -p sl-multirate --examples` прошёл; harness собран, но comparative-замеры не
  проводились (`NOT_MEASURED`).

Тесты, которые упали бы до исправления: счётчик backlog при скачке нагрузки (была ошибка
пере-anchoring и неверный счёт шагов), отложенная смена частоты при ненулевом backlog, порядок
одновременных таймеров и строгое отсутствие дрейфа за час симуляции.

## 8. Известные ограничения и риски

- Компонент **не подключён** к production; никакая новая частота сейчас не применяется. Это не
  готовая production-функциональность, а подготовленный интерфейс + доказательство его
  детерминизма.
- Постоянная перегрузка при `max_steps` сохраняет backlog неограниченно долго (но как счётчик,
  без роста памяти). Политика «догнать всё» выбрана сознательно, чтобы не потерять обязательные
  шаги. Если догнать физически невозможно, перегрузка остаётся видимой в `backlog`,
  `total_scheduling_delay_ns` и `execution_time_ns`; явный `resync`/`reset_round` допустим
  только на границе раунда, тихий сброс запрещён.
- `actual_hz` — среднее за интервал с создания/reset, а не скользящее окно; для alpha-метрик
  достаточно, для production-дашбордов интегратору стоит завести окно в `sl-metrics`.
- `Due.sim_time` — сэмпл симуляционного времени в момент выдачи; для всех шагов одного опроса
  он одинаков, даже если дедлайн был в прошлом. Системы, которым нужно время именно дедлайна,
  должны вычислять его из `order_time` и своего домена.
- linux-специфичных вызовов нет (только `std::time`), но сборка/тесты на Linux не запускались.
- `TimerId`/`payload` — opaque u64; отображение на реальные игровые таймеры и события остаётся
  за интегратором. Никаких dispatched RPC, damage и dirty-байтов crate не создаёт.
- Потерь внутри очереди нет, но producer обязан обработать `QueueError`: тихий `unwrap`
  недопустим.
- Проверка клиентом 14.2.9 и oracle-сравнение с ванилью не выполнялись; до этого experimental
  режим не должен становиться значением по умолчанию.

## 9. Итоговый SHA

SHA последнего коммита с кодом (описываемое изменение): `acfaab63c6b3b7da178e9d27800338143b677f3c`.
Этот отчёт фиксируется следующим коммитом; несовпадение SHA с HEAD объясняется только коммитом документации.
