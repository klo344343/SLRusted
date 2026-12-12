# Round 2 — агент 07: глубокий аудит репликации

Ветка `arch/round2-07-replication`, база аудита `e5cbb10`, исходная точка сравнения `8543b9b`.
Push, merge и rebase не выполнялись. Реальный игровой клиент не запускался.

**Итоговый статус: `NOT_READY_FOR_INTEGRATION`.**

Причины: подтверждённая неограниченная очередь надёжной отправки находится в `litenet` вне зоны
агента 07; сопоставимые A/B-бенчмарки Round 1.5 не проводились, пока активны другие агенты;
параллельный executor остаётся контрактом и не включён в production без доказательств.

## 1. Найденные дефекты и исправления

### 1.1. Executor мог потерять или испортить обязательное сообщение

До исправления `PackedStateJob` имел публичные поля, не отслеживал завершение, а результат
`build_packed` проверялся только `debug_assert_eq!`. В release-сборке executor мог пропустить
задание, вернуть неверный счётчик, дважды записать результат или запаниковать: `packed_time`
всё равно выставлялся, и недоставленные или битые байты уходили как готовые.

Исправлено в `crates/sl-net/src/world.rs`:

- все авторитетные поля задания закрыты; доступны только геттеры `net_id()`,
  `owner_payload()`, `observers_payload()`, `is_uncached()`, `is_done()`;
- единственный способ записать результат — `PackedStateJob::encode()`, он считает вызовы;
- `EntityStateExecutor::build_packed` обёрнут в `catch_unwind`;
- после выполнения проверяются и счётчик, и `encoded == 1` для каждого задания;
- при любой ошибке все активные записи помечаются `uncached`, packed-буферы очищаются, а
  сообщения кодируются на emit из авторитетных payload-ов в том же порядке слотов.

Ни один обязательный `EntityState` при этом не дропается. Параллельный executor не получает
`&mut World` и не может изменить net id, владельца или генерацию объекта.

### 1.2. Остатки данных в переиспользуемом буфере

`NetworkWriter::from_buffer` принимал уже заполненный `Vec<u8>` и продолжал писать в конец.
Любой вызов с непустым буфером произвёл бы сообщение с мусорным префиксом. Теперь буфер
очищается с сохранением ёмкости. `patch_u8` раньше молча игнорировал неверный индекс и оставлял
байт-заглушку в wire; теперь это явная ошибка программиста.

### 1.3. Частичная сериализация при панике

`serialize_component` писал байт длины, затем вызывал `on_serialize` прямо в writer вызывающего.
При панике `on_serialize` в буфере оставались незавершённые байты компонента. Добавлен
`NetworkWriter::truncate`; при панике writer откатывается к исходной позиции, после чего паника
продолжает раскручиваться. Внутренние caller-ы дополнительно очищают scratch перед повторным
использованием.

### 1.4. Отсутствовал публичный перенос владельца

`NetObject::owner` и `World::set_owner` были приватными. После спавна смена владельца не могла
выполняться через публичный API, а список получателей мог сохранить устаревший флаг
`owner`. Добавлен `World::set_owner(&mut server, net_id, owner, now)`: он меняет владельца,
инвалидирует owner-флаги в `visible` и рассылает `ChangeOwnerMessage` всем наблюдателям по
надёжному каналу. `is_local_player` вычисляется из live `players`.

### 1.5. Не хватало диагностических точек

Добавлены `World::packed_cache_bytes()`, `World::plan_slots()`,
`MirrorServer::transmit_queue()`, `MirrorServer::batcher_buffers()` и
`Batcher::buffered_bytes()`. Они используются новым harness-ом и могут служить источниками
метрик, не раскрывая внутренние поля.

## 2. Wire protocol parity

Сравнение выполнялось в `crates/sl-net/tests/wire_parity_baseline.rs` с локальными
транскрипциями writer-ов ревизии `8543b9b`: отдельный writer на тело компонента, owned `Spawn`,
отсутствие `from_buffer` и `patch_u8`. Покрыты:

- initial/delta serialization для 0, 1, 8, 40 и 3 компонентов;
- пустые и большие (70 000 байт) SyncVar-ы;
- маски с индексами >= 32 (`(1u32 << (i & 31))`);
- owner/observer payload-ы при `SyncMode::Owner`;
- повторное использование одного `SerializationScratch` после более крупного объекта;
- `SpawnRef` против owned `Spawn` для `None`, `Some(empty)` и 70-килобайтного payload-а;
- непустой входной буфер `from_buffer`;
- safety-байт длины тела > 255 (`(300 & 0xFF)`);
- откат при панике сериализации.

Все сравнения — побайтовые. Порядок полей, смещения, varint-ы и dirty masks совпадают с
`8543b9b`. Изменения в-place и borrowed-пути не изменили протокол SCP:SL 14.2.9.

Дополнительно `crates/sl-net/tests/replication_differential.rs` сравнивает полные последовательности
сообщений с независимой моделью legacy, включая генеративные последовательности из 8 сидов
по 60 шагов: spawn, update, destroy, ownership, observers, disconnect/reconnect, round restart
и повторный запрос того же tick-а.

## 3. TickPlan, слоты и жизненный цикл

- Слоты инвалидируются, но индексы не сдвигаются внутри подготовленного тика. Удалённый net id
  удаляется из `slot_by_id` и из всех `visible` до emit.
- Net id монотонен и не переиспользуется после `destroy` и `clear_scene`.
- `revision` поднимается при изменении объекта, наблюдателя, владельца и при сбросе сцены.
  Если world изменился после `prepare_tick`, `rebuild_visible` пересобирает получателей, не
  выполняя повторной сериализации и не очищая dirty-биты второй раз.
- Изменение значения после `prepare_tick` до следующего тика не попадает в уже подготовленный
  тик — то же поведение, что и в legacy.
- `SerializationScratch` переиспользует ёмкость writer-ов; тесты проверяют отсутствие утечки
  байтов между объектами и поколениями.
- Packed cache привязан не явно, а генерацией плана: `prepare_tick(now)` и `packed_time` гарантируют,
  что буферы соответствуют текущим payload-ам. Лимиты: 256 KiB на сообщение и 4 MiB суммарно;
  при исчерпании сообщение не отбрасывается, а кодируется на emit.

## 4. Semantics и executor

Проверены порядок и получатели:

- Spawn и initial state уходят до `ObjectSpawnFinished`; новый observer получает
  `ObjectSpawnStarted` → spawn-ы → `ObjectSpawnFinished`.
- `ObjectDestroy` уходит только бывшим наблюдателям; RPC по уничтоженному или неизвестному
  объекту не отправляется.
- `ClientRpc` соблюдает `observers` и `include_owner`; `TargetRpc` адресуется владельцу или явно
  указанному соединению.
- `SyncMode::Owner` не утекает посторонним наблюдателям: owner получает expanded payload,
  остальные — observer payload.
- Перенос владельца после `prepare_tick` меняет получателя в том же тике и дополнительно отправляет
  `ChangeOwnerMessage`.
- Произвольный порядок завершения заданий не влияет на порядок emit: сообщения идут в порядке
  слотов, то есть net-id порядке.
- Тесты покрывают executor, который пропускает задания, дублирует их, паникует и работает
  в обратном порядке. Во всех случаях байты совпадают с последовательным эталоном.

## 5. Packed cache

- Ограничен не только счётчик записей: `MAX_CACHED_PACKED_BYTES` ограничивает одно сообщение,
  `MAX_PACKED_CACHE_BYTES` — сумму `owner_packed + observers_packed` за тик.
- Записи рассматриваются в net-id порядке; при нехватке бюджета uncached остаются последние
  состояния. `World::packed_cache_bytes()` позволяет проверить границу в тесте и в метриках.
- Тест `packed_cache_budget_never_drops_states` создаёт больше уникальных состояний, чем вмещает
  бюджет, и требует полного побайтового совпадения с owned-путём.
- Oversized state не кэшируется, но всё равно доставляется; `pack_writer` очищается перед каждым
  fallback-вызовом.
- Fallback повторяет owned-путь и для пустых payload-ов: `entity_states_packed` не создаёт
  `EntityStateMessage` с пустым телом, если компонент доступен только наблюдателям
  (`SyncDirection::ClientToServer`). Тест `uncached_fallback_skips_empty_owner_payload` проверяет
  побайтовое совпадение с owned-путём и ловит эту ошибку до исправления.

## 6. Производительность и harness

Добавлен `crates/sl-net/examples/replication_audit.rs`:

- `bench <objects> <observers> <dirty%> <churn%> <ticks>` — wall, p50/p95/p99, аллокации,
  сериализованные байты, packed cache и сетевые буферы;
- `grid` — полная сетка 0/1/10/50/100% dirty × 20/40/50/100 observers × 100/500/950/2000
  объектов; ownership churn и mass spawn/destroy доступны через `bench`;
- `microhid` — ограниченные сценарии 10/50/100/200 объектов;
- cold/warm cache измеряются как первый и второй `entity_states_packed` в одном tick-е;
- `--features profiling` включает `CountingAllocator` и печатает число аллокаций/байт.

Команды запуска подготовленных бенчмарков:

```sh
cargo run --release -p sl-net --example replication_audit -- bench 100 20 10 0 30
cargo run --release -p sl-net --example replication_audit -- bench 100 20 10 10 30
cargo run --release -p sl-net --example replication_audit -- bench 950 40 100 0 40
cargo run --release -p sl-net --example replication_audit -- grid
cargo run --release -p sl-net --features profiling --example replication_audit -- microhid
```

`bench` принимает `<objects> <observers> <dirty%> <churn%> <ticks>`; `grid` — полная сетка,
`microhid` — ограниченные сценарии. Счётчики аллокаций доступны с `--features profiling`.

Сопоставимые A/B-замеры Round 1.5 **не запускались**, пока активны другие агенты. Локальные
sanity-прогоны (debug build, без сравнения с baseline):

| Сценарий | cold p50 / p95 / p99 | warm p50 / p95 / p99 | Байты | Аллокации |
|---|---|---|---|---|
| 100×20, 10% dirty | 0.116 / 0.150 / 0.165 ms | 0.037 / 0.046 / 0.048 ms | 216 000 | 5 212 / 150 240 B |
| 100×20, 10% dirty, 10% churn | 0.107 / 0.121 / 0.134 ms | 0.034 / 0.039 / 0.046 ms | 194 400 | 39 753 / 1 906 024 B |

`max_packed_cache_bytes` — 720 и 648 соответственно. Это не доказательство исправления
регрессии `10.743 → 11.569 ms`: для такого вывода нужна та же машина, release-сборка и
параллельная пара baseline/candidate без чужих сборок.

## 7. Micro-HID: read-only аудит пути

| Этап | Источник | Находка |
|---|---|---|
| Создание предмета | agent 08 → `World::spawn` | Начальное состояние сериализуется один раз на объект, далее `SpawnRef` переиспользуется для всех observers. Диагностика 10/50/100/200 даёт линейный рост аллокаций: 143/711/1419/2834. |
| Регистрация объекта | `world.rs`: `objects: BTreeMap`, `plan` | `plan_slots=0` во время массового spawn-а: delta-план не растёт, пока объекты не помечены dirty. |
| TickPlan / packed cache | `TickPlan`, `MAX_PACKED_CACHE_BYTES` | Два байтовых лимита, fallback без потери сообщений. Не источник 10 GB. |
| Mirror batching | `mirror_proto::Batcher` | `current` удерживает сообщения до send tick-а. Порог надёжного канала — `65535 * (MTU - 6)`, то есть несколько МБ; 200 объектов × 2 observers дают 30 016 байт в батчерах. Рост линейный. |
| Reliable outgoing | `crates/litenet/src/channel.rs`: `ReliableChannel::outgoing`, `add_to_queue`, `send_next_packets` | **Подтверждённая неограниченная структура.** `add_to_queue` делает `push_back` без лимита; `send_next_packets` переносит в `pending` не более `WINDOW_SIZE` пакетов. Остаток растёт, если клиент не успевает ack-ать или сокет не успевает опустошаться. Каждая посылка — отдельный `Packet(Vec<u8>)`, фрагменты клонируются. |
| Fragmentation | `crates/litenet/src/host.rs`: `Host::send` | Большой batch режется на фрагменты и каждый попадает в тот же unbounded `outgoing`. Лимит `max_transmit_queue` ограничивает только датаграммы к сокету, не outgoing reliable. |
| Повторная отправка | `ReliableChannel::pending`, `try_send` | `pending` ограничен окном, но retransmissions клонируют пакеты и усиливают давление на сокет и Ack. |
| Disconnect cleanup | `Host::remove_peer` | Удаление peer-а роняет весь `Peer` вместе с каналами и очередями. Это объясняет восстановление после отключения клиента. |

Ограниченный диагностический прогон (`cargo run -p sl-net --features profiling --example
replication_audit -- microhid`) показал:

| Объекты | batcher bytes | live bytes delta | plan slots |
|---:|---:|---:|---:|
| 10 | 1 516 | 6 344 | 0 |
| 50 | 7 516 | 34 408 | 0 |
| 100 | 15 016 | 67 336 | 0 |
| 200 | 30 016 | 132 096 | 0 |

Причину роста до ~10 GB нельзя установить с достоверностью без клиента, heap snapshot-а и
измерения самой очереди: цепочка `Batcher` до send tick-а → fragmentation → unbounded
`ReliableChannel::outgoing` → retransmissions — непроверенная гипотеза, а не доказанный диагноз.

Рекомендации интегратору (без изменения протокола и без потери обязательных сообщений):

- **Byte budget:** ввести настраиваемый per-peer бюджет в байтах для `outgoing`, считая не только
  число `Packet`, но и длину каждого пакета и созданные фрагменты; `max_transmit_queue` сюда не
  входит. При превышении бюджета сначала уплотнять или откладывать заменяемые не-обязательные
  данные, а не удалять уже принятые к отправке обязательные сообщения.
- **Backpressure:** публиковать заполнение бюджета как метрику и сигнал планировщику/driver-у;
  для перегруженного peer-а пропускать новые state-обновления, продолжая отправлять `Spawn`,
  `Scene`, `ObjectDestroy`, `ChangeOwner` и RPC. Классификация `EntityState` как заменяемого
  сообщения остаётся за интегратором.
- **Медленные клиенты:** отслеживать ack latency, outstanding bytes и retransmissions; при
  устойчивом превышении бюджета не накапливать очередь неограниченно, а применять указанный
  backpressure и, если обязательные сообщения нельзя доставить в рамках бюджета, выполнять
  управляемый disconnect с метрикой вместо тихой потери. Произвольное удаление обязательных
  reliable-сообщений не вводилось.

## 8. Интеграционный контракт

Жизненный цикл одного sending tick-а:

1. **snapshot** — без копии: `prepare_tick(now)` читает живой `World`; `lifecycle_epoch`
   позволяет отклонять устаревшие внешние handle-ы.
2. **prepare** — один раз на `now`: сериализация dirty-объектов, слоты, `visible`, owner/observer
   payload-ы. Dirty-биты сбрасываются только после успешной сериализации компонента.
3. **execute** — только `PackedStateJob`; задания независимы, можно делить на непересекающиеся
   срезы и выполнять в любом порядке. Executor — `Send`, но не `Sync`; он не имеет доступа к
   `World` и не должен удерживать заимствованные данные после возврата.
4. **validate** — главный поток проверяет счётчик и `encoded == 1`; при ошибке/панике включается
   fallback на emit. Результат не коммитится частично.
5. **commit** — `packed_time = now`; `visible` пересобирается при изменении `revision`; emit идёт
   в порядке слотов для каждого соединения.
6. **send** — `MirrorServer::broadcast_packed` батчит и кладёт в `transmits`; driver вызывает
   `Host::send`. Репликация имеет собственную частоту и не заставляет gameplay обновляться
   с той же частотой.

| Агент | Контракт |
|---|---|
| 01 Resource Architecture | Слоты и writer-ы живут в `World`/`TickPlan` и переиспользуются; не передавать handle объекта между генерациями без `lifecycle_epoch`. Память под packed cache имеет жёсткие границы. |
| 02 Dependency Graph | Репликация зависит от `World` и `Component`, но не от порядка gameplay-обновлений. Источник dirty — установка SyncVar/List или spawn/destroy/owner. |
| 03 Worker Pool | Параллелизовать только `PackedStateJob`. Обязателен `encode()` ровно один раз на задание; любой skip/duplicate/panic обрабатывается fallback-ом. Запрещена прямая мутация `World` из worker-ов. |
| 04 Adaptive Scheduler | Вызывать replication tick независимо от gameplay tick; `now` должен идти от монотонных часов отправки. Повтор того же `now` возвращает кэш. Backpressure читать из queue/batcher метрик. |
| 05 Multi-Rate Runtime | Выделить отдельные часы для replication Hz; snapshot/prepare/commit не должны совпадать с gameplay fixed step. |
| 08 Gameplay Systems | Спавн/уничтожение/владение/RPC — только через `World`; компоненты меняют `ComponentState`, после чего dirty bits выставляются setter-ами. Не писать `owner` напрямую. |
| 10 SLForge / Runtime Monitor | Метрики ниже; плагины не должны мутировать `World` из worker threads. Привязка к генерациям через `lifecycle_epoch`. |

## 9. Метрики для Runtime Monitor

| Метрика | Источник сегодня | Комментарий |
|---|---|---|
| Replication Hz | caller-side count `broadcast_packed` | Счётчик должен вести driver/агент 05; в `sl-net` готового gauge нет. |
| Replication execution time | wall вокруг prepare+execute+emit | Есть в `replication_audit`; production-gauge нужно добавить. |
| Network objects | `World::objects().count()` → `sl_metrics::net_objects` | Gauge уже объявлен, обновляет владелец. |
| Dirty objects | считать в `prepare_tick` | Источник добавить в `sl-net`. |
| Observers | сумма `plan.visible` / `NetObject::observers()` | Публичного счётчика ещё нет. |
| Serialized bytes/sec | сумма payload/emit bytes за tick | Есть в harness; production-счётчик добавить. |
| Sent bytes/sec | `sl_metrics::bytes_out` | Уже есть. |
| Reliable queue size/bytes | `MirrorServer::transmit_queue()`, `batcher_buffers()` | Для LiteNetLib `ReliableChannel::outgoing` нужна новая метрика в `litenet`. |
| Fragmentation | `sl_metrics::fragments_dropped`, `fragment_timeouts`, `fragment_assemblies` | Исходящие фрагменты отдельно не считаются. |
| Retransmissions | нет | Требует счётчика в `ReliableChannel::try_send`. |
| Packed cache hit rate | cached vs uncached entries в `ensure_packed` | Счётчики добавить в `sl-net`. |
| Stale results | число `validate`-провалов executor-а | Счётчик добавить в `sl-net`. |
| Backpressure | `sl_metrics::send_queue_datagrams`, `send_queue_bytes`, `send_queue_drops` | Уже есть; не покрывает reliable outgoing. |

## 10. Оставшиеся риски

1. Unbounded `ReliableChannel::outgoing` и гигантский порог `Batcher` — вне зоны агента 07;
   требуют изменения `litenet` и решения по backpressure.
2. A/B-сравнение с `8543b9b` в release-сборке не выполнялось из-за активных чужих сборок;
   регрессия Round 1.5 формально не закрыта.
3. Параллельный executor не используется в production; безопасность конкретной worker pool
   реализации должна быть проверена отдельно.
4. Wire parity проверена байт-в-байт на модельных входах, но не на реальном клиенте.

### 10.1. Оставшиеся проверки с официальным клиентом

Не выполнялись; их должен провести интегратор или владелец:

1. Подключить официальный клиент 14.2.9 и подтвердить приём `Spawn`, `Scene`, `EntityState`,
   `ChangeOwner`, `ObjectDestroy` и RPC без desync и disconnect.
2. На воспроизводимом массовом spawn-е снять heap snapshot до и после, сравнить RSS/heap и
   подтвердить или опровергнуть гипотезу роста до ~10 GB.
3. Измерить per-peer `outgoing` bytes/packets, ack latency, retransmissions и фрагменты при
   обычном и искусственно медленном клиенте; проверить, что byte budget и backpressure не теряют
   обязательные reliable-сообщения.
4. Повторить release A/B `8543b9b` против кандидата на той же машине и без чужих сборок, особенно
   для full-dirty p50 и нестабильного p99.

## 11. Реальные проверки

| Проверка | Результат |
|---|---|
| `cargo fmt --all -- --check` | ok |
| `cargo check -p mirror-proto -p sl-net --all-targets` | ok |
| `cargo test -p mirror-proto -p sl-net` | ok, 66 tests + 1 doctest |
| `cargo clippy -p mirror-proto -p sl-net --all-targets -- -D warnings` | ok |
| `git diff --check` | ok |

## 12. Файлы

- `crates/mirror-proto/src/buffer.rs`
- `crates/mirror-proto/src/component.rs`
- `crates/mirror-proto/src/batch.rs`
- `crates/sl-net/src/world.rs`
- `crates/sl-net/src/server.rs`
- `crates/sl-net/tests/wire_parity_baseline.rs`
- `crates/sl-net/tests/replication_differential.rs`
- `crates/sl-net/examples/replication_audit.rs`
- `crates/sl-net/examples/common/replication_workload.rs`
- `crates/sl-net/Cargo.toml`
- `docs/round-2/07-replication-audit.md`
