# Round 2 — агент 07: репликация

## Статус

Ветка `arch/round2-07-replication`, база `8543b9b3852277b30321ed0a0b20803c8413e80c`.
Изменения готовятся отдельными коммитами; push, merge и rebase не выполнялись.

Путь репликации разделён на этапы: авторитетные данные → выбор получателей → построение
сообщений → запись в `MirrorServer` → существующий транспорт. Production по-прежнему использует
последовательный execution; параллельный executor описан только как интерфейс и не включается.

## Факты, с которых начиналась работа

Из [интеграционного сравнения](../round-1-5/integration/benchmark-comparison.md):

- owned replication, 950 объектов × 40 наблюдателей, 100% dirty: p50 `10.743 → 11.569 ms`
  (+7.7%), p95 `12.826 → 13.889 ms` (+8.3%); все пять кандидатских p50 превысили baseline.
- packed replication, 950 × 20, 10% dirty: p50 `893.2 → 729.1 µs`, но p99
  `1,107.6 → 1,384.1 µs`; разброс кандидатского p99 — `789.0…1,496.7 µs` на пяти парах.
  Это измеренный нестабильный хвост, а не доказанная причина.

Дифф `4c86cfe..224bae9` показал два изменения в горячем пути: `payloads`/`packed` стали
`BTreeMap`, а `rebuild_visible` стал делать `objects.get(net_id)` для каждого состояния.
При 950 объектах × 40 наблюдателях это ~38 000 лишних поисков по дереву за тик. Порядок
`BTreeMap` нужен был только для сохранения net-id порядка; здесь он заменён слотовым планом.

## Что изменилось

### 1. Авторитетные данные и слотовый план

- `TickPlan` хранит `entries: Vec<TickEntry>` вместо двух `BTreeMap`. Слоты переиспользуются
  между тиками и заполняются в порядке обхода `objects`, поэтому порядок отправки остаётся
  net-id порядком.
- `VisibleState` хранит `slot`, а не `net_id`. На этапе emit нет поиска по `net_id` для каждой
  пары объект×наблюдатель: поиск по объекту делается один раз на состояние при rebuilding.
- Уничтожение объекта только инвалидирует слот и удаляет его из `visible`; индексы остальных
  слотов в уже подготовленном тике не сдвигаются. Удалённый `net_id` не может возродиться
  из кэша.
- `clear_scene`, disconnect и destroy очищают слоты и буферы, сохраняя ёмкость там, где это
  безопасно.

### 2. Сериализация

- `serialize_component` пишет тело сразу в `NetworkWriter` вызывающего и патчит однобайтовую
  длину через `NetworkWriter::patch_u8`. Раньше на каждый компонент создавался временный writer.
- `SerializationScratch` и `serialize_server_with` переиспользуют writer-ы между объектами.
  На выходе по-прежнему два `Vec<u8>` (owner и observers), но временные write-аллокации убраны.
- Начальное состояние при массовом спавне сериализуется один раз на объект и затем
  переиспользуется для всех готовых наблюдателей через `SpawnRef` / `write_spawn`. Побайтовый
  формат `SpawnMessage` не изменился.
- `serialize_server` оставлен как обёртка для существующих вызывающих и differential-тестов.

### 3. Построение сообщений

- Один `PackedStateJob` создаётся на уникальный payload объекта, а не на пару объект×наблюдатель.
  У задания заимствованы owner/observer payload-ы и соответствующие packed-буферы плана.
- `EntityStateExecutor` — описание параллелизуемого этапа; `SequentialEntityStateExecutor`
  используется по умолчанию. `World::set_entity_state_executor` позволяет подставить другой
  executor, не меняя протокол и порядок emit.
- Пакет `EntityState` пишется в уже существующий `Vec<u8>` через
  `NetworkWriter::from_buffer`, без дополнительного копирования и с сохранением ёмкости.

### 4. Ограничения буферов

- `MAX_CACHED_PACKED_BYTES = 256 KiB`: одно сообщение больше лимита не кэшируется.
- `MAX_PACKED_CACHE_BYTES = 4 MiB`: суммарный кэш packed-состояний одного тика.
- При превышении лимита сообщение **не отбрасывается**: оно кодируется в общий writer на emit
  и доставляется каждому получателю. Это компромисс между памятью и повторной работой.
- Выборка идёт в net-id порядке, поэтому при нехватке бюджета uncached остаются последние
  состояния; обязательные lifecycle-сообщения (`Spawn`, `ObjectDestroy`, `ObjectSpawnStarted`,
  `ObjectSpawnFinished`) в кэше не участвуют и не дропаются.

## Сохранённые инварианты

- Packed и owned пути дают те же байты, что и `Message::EntityState{..}.encode()`.
- Owner и observer payload-ы соответствуют `NetworkIdentity.SerializeServer`: владелец получает
  расширенный набор, остальные — observer payload; `SyncMode::Owner` не утекает другим клиентам.
- Late join, reconnect, ownership churn, destroy/recreate и `clear_scene` перестраивают список
  получателей из живого состояния без повторной сериализации компонентов в том же тике.
- Нет stale net id: инвалидация слота убирает состояние из `visible` до отправки.
- Порядок сообщений для соединения — net-id порядок обхода объектов.

## Тесты

В `crates/sl-net/src/world.rs`:

- packs/buffer cache bounds and uncached byte-identical fallback;
- executor gets one job per unique payload, same tick/observer does not add jobs;
- сетка 0/1/10/50/100% dirty × 20/40/50/100 наблюдателей: owned и packed совпадают побайтово;
- массовый spawn 800 объектов × 2 наблюдателя: 800 сериализаций начального состояния,
  1600 spawn-сообщений, исходящая очередь полностью опустошается;
- обновлённые проверки cleanup после destroy/disconnect/clear_scene для слотов.

В `crates/mirror-proto/src/{buffer,component,messages}.rs`:

- in-place component prefix equivalence;
- reusable scratch без утечки состояния между вызовами;
- borrowed `SpawnRef` byte-equivalent to the owned `Message::Spawn`.

Существующий `crates/sl-net/tests/replication_differential.rs` продолжает сравнивать обе ветки
с независимой моделью legacy по полным байтам: spawn/destroy, late observer, reconnect,
clear_scene, owner/observer payloads, oversized SyncVar и broadcast paths.

## Проверки и ограничения

Целевые проверки выполнялись в отдельном `CARGO_TARGET_DIR` с `CARGO_BUILD_JOBS=1`. Общий
cargo-лок всё ещё регулярно занят чужими сборками, поэтому полная сборка workspace и
сравнительные бенчмарки по указанию владельца не запускались.

| Проверка | Результат |
|---|---|
| `cargo fmt --all -- --check` | ok |
| `cargo check -p sl-net --all-targets` | ok |
| `cargo test -p mirror-proto -p sl-net` | ok, 55 tests + doctests |
| `cargo clippy -p mirror-proto -p sl-net --all-targets -- -D warnings` | ok |

Первый прогон диагностического теста массового спавна выявил ошибку в самом тесте: сообщения
не были сброшены из `Batcher` в `Transmit`. После добавления `server.flush` тест зелёный; код
сериализации и отправки из-за этого не менялся.

## Не сделано

- Изолированные A/B бенчмарки full-dirty и packed p99 в этом проходе не выполнялись: общий
  cargo-лок удерживается другой сборкой, а параллельные замеры запрещены условиями раунда.
  Причина ~10 GB при спавне ~800 MicroHID статистически не подтверждена; найденные вне зоны
  агента unbounded `Batcher`, `MirrorServer::transmits` и reliable outgoing LiteNetLib требуют
  отдельного решения интегратора.
- Экспериментальная многопоточность не подключена в production; `EntityStateExecutor` — только
  контракт для будущей проверенной реализации.
- Реальный игровой клиент не запускался.

## Файлы

- `crates/sl-net/src/world.rs`
- `crates/mirror-proto/src/buffer.rs`
- `crates/mirror-proto/src/component.rs`
- `crates/mirror-proto/src/messages.rs`
- `docs/round-2/07-replication.md`
- `README.md`, `PLAN.md`
