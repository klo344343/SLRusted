# Round 1.5 — агент 03: репликация

## Статус

Оптимизированный путь репликации (`TickPlan` + packed `EntityState`) проверен побайтово против
независимой модели legacy-типа. Найденные дыры инвалидации устранены; лишняя работа чистого тика
убрана. Финальные изолированные замеры остаются за интегратором: локальные цифры ниже получены в
общей среде с другими агентами и являются предварительными.

База для сравнений: `7956bc30a3e548d09522faf6d81c502e75ddd92b`. Интеграционная ветка на момент
начала работы: `4c86cfe49e404c36749c2d40037a5a2f30a1f383`. Ветка агента:
`opt/round15-03-replication`. Ветка не сливалась и не пушилась.

## Что было неверно до исправления

1. `prepare_tick` строил `plan.visible` для каждой пары объект×наблюдатель, даже когда payload
   пуст. В сценарии 950 объектов × 40 наблюдателей это ~38 000 `HashMap::entry` на чистый тик —
   прямой источник регрессии `325.2 → 414.2 µs`, зафиксированной в
   `docs/night-optimization/integration/benchmark-comparison.md`.
2. `VisibleState` кэшировал флаг `owner`. Наблюдатель, добавленный после подготовки тика, не
   получал состояние, хотя legacy перечитывал живой `observers`/`owner`.
3. `World::destroy` удалял объект из `visible`, но оставлял `payloads`/`packed` для его `net_id`.
   Это не приводило к повторной отправке, но оставляло мёртвые записи в плане.
4. net ids инкрементировались unchecked; при `u32::MAX` в release произошёл бы wrap и повторное
   использование id.
5. `replication_bench` вызывал `set_ready`/`on_ready`, но не `add_player`, поэтому `players` и
   observer sets были пусты — старые цифры 1.2–49 µs из `docs/night-optimization/04-replication.md`
   не измеряли репликацию.

## Исправления

- `prepare_tick` пропускает объекты без наблюдателей и без dirty-компонентов. `payloads` стал
  `BTreeMap`, чтобы порядок сообщений совпадал с обходом `objects` в legacy.
- Появился `World::revision` / `TickPlan::visible_revision`. При изменении observer set в том же
  тике перестраивается только `visible` из закешированных payloads: компоненты не сериализуются
  повторно и dirty-биты не очищаются второй раз.
- Флаг владельца кэшируется в `VisibleState`, но все изменения владельца проходят через
  приватный `World::set_owner`, который инвалидирует `visible`. Публичного transfer API нет.
- `destroy` удаляет `payloads`/`packed` для удалённого `net_id`; `clear_scene` сбрасывает план и версию.
- Инкремент net id заменён на `checked_add(1)` во всех трёх местах.
- Бенчмарки переписаны на реальных игроков и точные доли dirty (0/1/10/50/100%) через
  `ceil(objects * percent / 100)` с вращающимся окном; значение SyncVar меняется каждый тик.
  Для 10% сохранена формула `(index + tick) % 10`, чтобы checksum базового бинарника остался
  сравнимым; для новых 1%/50% используется вращающееся окно.

## Побайтовые дифференциальные тесты

`crates/sl-net/tests/replication_differential.rs` содержит независимую модель legacy и два
идентично управляемых `World`. Сравниваются полные `Vec<Vec<u8>>` закодированных `EntityState`,
а не чексуммы. Покры сценарии:

- spawn/despawn, destroy/recreate, монотонность net id;
- observers, `force_hidden`, добавление наблюдателя после подготовки тика;
- reconnect того же `conn`, `on_disconnected`, `clear_scene`, рестарт раунда;
- owner/observer payloads (`SyncMode::Owner`), смена владельца (unit test в `world.rs`);
- role change (смена SyncVar и prefab-полей), SyncVar после подготовки, повторная подготовка;
- порядок сообщений и owned API против packed path;
- `broadcast` против `broadcast_packed` с lifecycle churn и oversized payload (`mtu: 12`, 500 КБ);
- channel/batching и max message size проверяются на уровне `Vec<Transmit>`.

Red-тест до исправления: добавление наблюдателя после подготовки давало `actual=[]` против
`expected=[EntityState]` для conn 2. После исправления все тесты зелёные.

## Ретенция памяти

Юнит-тесты в `world.rs` проверяют:

- `visible` после чистого тика очищается, но сохраняет capacity;
- после destroy в `payloads`/`packed` нет мёртвых `net_id`;
- после disconnect удаляется запись `visible[conn]`;
- `clear_scene` не оставляет stale payloads и переиспользует capacity контейнеров;
- net ids не повторяются после destroy и scene reload.

`HashMap::clear/remove`, `Vec::clear/retain` сохраняют capacity, но не растут без границы;
единственный неограниченный рост, найденный в ревью, — profiling collector вне зоны агента.

## Бенчмарки

### Методика

- `replication_compare`: общий owned-message workload; большая часть сетки совпадает с базовым
  бинарником (450/1 и 950/40 при 0/10/100% dirty), плюс 1%/50%, 20/50/100 наблюдателей,
  visibility и churn.
- `replication_compare_packed`: production `broadcast_packed` + `poll_transmit`, без UDP; считает
  entity messages, байты, батчи, wire bytes и order-independent checksum.
- `replication_bench`: исправленный микробенч с реальными observer sets, долью dirty и
  preflight-проверкой fan-out.
- Все бенчмарки используют один и тот же `examples/common/replication_workload.rs` и детерминированный
  порядок объектов. Измерения в этой среде не изолированы; финальные сравнения с чередованием
  порядка и SHA-256 бинарников — за интегратором. Checksum 10% совпадает с базовым, 1%/50% —
  новые сценарии без базового эталона.

Команды для локального воспроизведения (тяжёлые сборки — через `tools/run-locked.ps1`):

```sh
cargo test -p sl-net --test replication_differential
cargo run --release -p sl-net --example replication_compare -- 950 40 10
cargo run --release -p sl-net --example replication_compare_packed -- 950 40 10
cargo run --release -p sl-net --example replication_bench -- 950 40 10
```

### Локальные результаты (предварительные)

Все числа ниже — p50 в микросекундах на тик, полученные в общей среде; p95/p99 и
checksum выводятся теми же бинарниками. `replication_compare` измеряет owned-путь с encoding,
`replication_compare_packed` — production `broadcast_packed` вместе с батчингом и разбором
исходящих батчей, поэтому два столбца не являются прямым A/B одной и той же работы. Для каждой
строки checksum owned и packed совпадает (например, 950/40 при 10% — `5e9401dbda39cb90`).

| объекты / наблюдатели | dirty | owned | packed |
|---|---:|---:|---:|
| 450 / 1 | 0% | 1.9 | 4.8 |
| 450 / 1 | 10% | 48.0 | 68.7 |
| 950 / 40 | 0% | 5.5 | 34.6 |
| 950 / 40 | 1% | 113.2 | 237.0 |
| 950 / 40 | 10% | 1159.6 | 1418.0 |
| 950 / 40 | 50% | 5356.5 | 9222.9 |
| 950 / 40 | 100% | 11773.5 | 14047.9 |

Масштабирование по наблюдателям (450 объектов, 10% dirty, p50 µs):

| наблюдатели | owned | packed |
|---:|---:|---:|
| 20 | 263.9 | 476.3 |
| 50 | 737.7 | 1434.8 |
| 100 | 1366.4 | 2490.8 |

Сценарии интересов и жизненного цикла (950/40, 10% dirty, p50 µs): `visibility=50` —
956.9 owned / 1424.3 packed; `churn=1` — 2285.4 owned / 1564.1 packed. Чистый тик больше не
строит 38 000 пар объект×наблюдатель: 5.5 µs owned против 34.6 µs packed, где последний
включает служебные TimeSnapshot-батчи для 40 соединений.

Микробенч `replication_bench` (2000 тиков, среднее): 950/40 при 0% — 6.9 µs owned /
56.2 µs packed; при 10% — 1954.7 µs owned / 2414.4 µs packed. Историческая регрессия чистого
тика `325.2 → 414.2 µs` из integration-отчёта после этого изменения локально не наблюдается,
но изолированное сравнение с baseline всё ещё требуется.

### Отрицательные результаты

- Старые утверждения о ~24x из `docs/night-optimization/04-replication.md` не воспроизведены и не
  должны использоваться: исходный benchmark не создавал наблюдателей.
- `force_hidden` не используется в production после спавна; smoke-тест мутации этого поля не
  доказывает поведение клиента.

## CLIENT QA

Сценарии для владельца (клиент не запускался):

1. Подключить 2+ клиентов, дождаться спавна всех объектов; убедиться, что SyncVar-изменения
   приходят каждому ровно один раз за тик и в одном порядке.
2. Подключить третьего клиента в середине тика; он должен получить те же состояния, что и
   существующие клиенты, без повторной отправки другим.
3. Отключить владельца объекта; его объекты исчезают, остальные наблюдатели продолжают получать
   состояние. Повторное подключение с тем же id должно показать те же объекты.
4. Сменить раунд (`clear_scene` + respawn): net id должны быть новыми, старые состояния не
   приходят.
5. Проверить отсутствие "залипаний" после массового despawn и 10–15 минут работы: счётчики
   messages/bytes не должны расти на чистых тиках.

## Не сделано / не измерено

- Изолированное сравнение baseline vs оптимизированный commit с чередованием запусков — за
  интегратором.
- Реальная сеть/UDP и приёмка игровым клиентом — не проводились.
- Передача владения во время игры не имеет публичного API; покрыта только внутренним тестом.
- `force_hidden` после спавна не влечёт `ObjectHide`; это поведение унаследовано от legacy.

## Файлы

- `crates/sl-net/src/world.rs`
- `crates/sl-net/tests/replication_differential.rs`
- `crates/sl-net/examples/common/replication_workload.rs`
- `crates/sl-net/examples/replication_compare.rs`
- `crates/sl-net/examples/replication_compare_packed.rs`
- `crates/sl-net/examples/replication_bench.rs`
- `README.md`, `PLAN.md`
