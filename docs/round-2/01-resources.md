# Round 2 — Agent 01: владение ресурсами и жизненный цикл `Session`

**Дата:** 2026-11-29\
**Ветка:** `arch/round2-01-resources`\
**База:** `8543b9b3852277b30321ed0a0b20803c8413e80c`\
**Статус:** реализовано и проверено локально; push, merge и rebase не выполнялись.

## Что сделано

Введён модуль `crates/sl-game/src/resources.rs` с типизированным описанием девяти логических
групп состояния: `Player`, `Inventory`, `Physics`, `Scp`, `Facility`, `Round`, `Effect`, `Network`,
`Runtime`. Это описание владения и зависимостей, а не второй authoritative world.

Реально вынесено 35 полей `Session` в четыре владельца:

- `NetworkIds` — 19 неизменяемых message id, ранее разбросанных по `Session`;
- `RuntimeScratch` — 8 полей временных буферов и сети (position writers/packets, effect ticks,
  physics updates, firearm context, `send_rate`, `send_cooldown`);
- `PlayerIdentityResources` — 6 полей имён, custom info, vc privacy, identity, retired identity и
  death screens;
- `ShieldResources` — 2 приватных тайминга Hume Shield.

Остальные группы доступны через `SessionViews` как borrow-only проекции уже существующих полей
`Session`. Копирования состояния нет: каждое поле входит ровно в одну проекцию. Последовательный
production-путь не переключён на новое планирование; `SessionViews` и очередь подготовленной работы
являются подготовленным контрактом для будущей работы.

`ResourceDeclaration` фиксирует `owner`, `reads`, `writes` и `invalidated_by` для каждой группы.
Текущая семантика `writes` намеренно включает саму группу: обновление группы всегда пишет в неё.
`reads` не включает собственную группу. Таблицы не используются для параллельного планирования без
дополнительного аудита.

Добавлен явный жизненный цикл `ResourceLifecycle`:

- `begin`/`end` запрещают вложенные переходы;
- `record` для синхронных переходов;
- история ограничена 64 событиями;
- `generation` инкрементируется только на `RoundRestarted` и `Shutdown`;
- хуки встроены в `SessionCreated`, `RoleChanged`, `PlayerDisconnected`, `ObjectDestroyed`,
  `RoundEnded`, `RoundRestarted`;
- `note_shutdown()` — явная точка остановки, которую должен вызвать интегратор.

Добавлены `PreparedWork<T>` и `BoundedWorkQueue<T>`. Очередь имеет фиксированную ёмкость,
отвергает переполнение через `QueueError::Full`, выдаёт монотонные `sequence` и дренирует результаты
строго в порядке FIFO. Генерация в `PreparedWork` позволяет отбросить результат, посчитанный до
рестарта раунда или остановки сессии.

## Файлы

| Файл | Изменение |
|---|---|
| `crates/sl-game/src/resources.rs` | Новый модуль: группы, декларации, lifecycle, владельцы, projections, prepared work queue, 8 unit-тестов. |
| `crates/sl-game/src/lib.rs` | Подключён `pub mod resources;`. |
| `crates/sl-game/src/session.rs` | Новые поля-владельцы, конструктор, хуки lifecycle, `resources_mut()`, `resource_lifecycle()`, `note_shutdown()`, integration-тесты. |
| `crates/sl-game/src/session/{admin,firearms,grenade_actions,hitreg,jailbird,marshmallow,microhid,movement}.rs` | Переход на `session.network.*` и `runtime.scratch.*`. |
| `crates/sl-game/src/session/scp049.rs`, `scp0492.rs`, `scp079.rs`, `scp096.rs`, `scp106.rs`, `scp1509.rs`, `scp939.rs` | Переход на `network.subroutine_id`/`network.hitmarker_id`. |

Extractor’ы не менялись, `data/world` перегенерировать не нужно. Никакие данные, производные от
игры, и ключи Central Server в коммит не добавлены.

## Инварианты

1. Существует только один авторитетный мир. `SessionViews` содержит `&mut`-ссылки на поля `Session`,
   а не копии; поле не может попасть в две проекции.
2. `NetworkIds` создаётся один раз в конструкторе `Session` и не меняется во время сессии.
3. `RuntimeScratch` остаётся владельцем своих буферов; `reset_for_tick()` очищает данные, но
   сохраняет ёмкость аллокаций. `send_rate` сохраняет прежнее игровое правило
   `1 / clamp(tickrate, 10, 60)`.
4. `PlayerIdentityResources::forget()` сохраняет прежний лимит в 4096 retired identity;
   `ShieldResources::forget()` удаляет кэши строго для одного соединения.
5. Lifecycle не допускает вложенности; один успешный переход записывается один раз. Generation
   меняется только на рестарте/остановке, поэтому stale prepared work можно отбросить на применения.
6. `BoundedWorkQueue` не растёт сверх ёмкости и не переупорядочивает результаты.
7. В новом коде нет `unsafe`, `Mutex`, `RwLock`, второй копии мира или изменений сетевого
   протокола SCP:SL 14.2.9.
8. Production-цикл остаётся последовательным; экспериментальная подготовка работы не подключена
   к игровому пути.

## Публичные интерфейсы

`crates/sl-game/src/resources.rs` экспортирует:

- `ResourceGroup`, `ResourceOwner`, `Access`, `ResourceRequest`, `ResourceDeclaration`,
  `RESOURCE_DECLARATIONS`;
- `LifecycleEvent`, `ResourceLifecycle`;
- `NetworkIds`, `RuntimeScratch`, `PlayerIdentityResources`, `ShieldResources`;
- `SessionViews` и девять структур проекций: `PlayerResources`, `InventoryResources`,
  `PhysicsResources`, `ScpResources`, `FacilityResources`, `RoundResources`, `EffectResources`,
  `NetworkResources`, `RuntimeResources`;
- `PreparedWork<T>`, `QueueError`, `BoundedWorkQueue<T>`.

`Session` экспортирует:

- `resources_mut() -> SessionViews<'_>` — единственный API, выдающий несколько групп сразу;
- `resource_lifecycle() -> &ResourceLifecycle`;
- `note_shutdown() -> bool`.

Часть полей новых владельцев имеет видимость `pub(crate)`: это внутренний контракт `sl-game`, а не
новый публичный сетевой или игровой API.

## Действия интегратора

1. Оставить текущий последовательный вызов игрового цикла без изменений. Не вызывать
   `resources_mut()` из разных потоков одновременно.
2. В точке остановки runtime один раз вызвать `session.note_shutdown()` до `drop(Session)`.
   Возврат `false` означает, что уже идёт другой lifecycle-переход; такую ситуацию нужно сообщить
   как ошибку интеграции.
3. Если позже появится планировщик, он должен аудировать и уточнить `reads`/`writes` для каждой
   системы, передавать только необходимые проекции, захватывать `generation()` при подготовке
   работы и не применять `PreparedWork` с устаревшей генерацией. Дренировать очередь строго через
   `drain_in_order()` на потоке-владельце.
4. Не оборачивать всю `Session` в `Mutex`/`RwLock` и не создавать вторую копию authoritative state.

## Проверки

| Проверка | Результат |
|---|---|
| `cargo fmt --all` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS, без предупреждений |
| `cargo check --workspace --all-targets` | PASS |
| `cargo test -p sl-game --lib` | PASS, 481 тест, 0 failures |
| `cargo test --workspace --exclude sl-game` | PASS, все suites; 1 тест `sl-auth` намеренно ignored (`live_central_server_token_key`) |
| `git diff --check` | PASS |

Отдельные регрессионные тесты подтверждают: декларации покрывают все девять групп; конфликты
запросов возникают только при записи; lifecycle не допускает вложенности и ограничивает историю;
`send_rate` сохраняет clamp `10..=60`; retired identity ограничены; очередь отклоняет переполнение
и выдаёт работу по порядку; `resources_mut()` изменяет то же состояние `Session`, а не его копию;
disconnect, role change и shutdown записывают lifecycle.

Сборки и тесты 사용или отдельный `CARGO_TARGET_DIR`
`C:\Users\Finor\AppData\Local\Temp\opencode\slrusted-round2-01-target` и `CARGO_BUILD_JOBS=2`.
Параллельных сборок против одного target directory не запускалось. Клиент не запускался.

## Риски и честные ограничения

- Декларации `reads`/`writes` описывают текущий последовательный код консервативно и не являются
  доказательством безопасности параллельного выполнения. Планировщик появится только после
  отдельного аудита.
- `SessionViews` даёт широкий доступ к целым группам. Для тонкого планировщика потребуются более
  узкие контракты на уровне систем.
- Хуки lifecycle используют `debug_assert!`: в release-сборке неуспешный переход не вызовет панику.
  Интегратор должен соблюдать контракт и проверять `note_shutdown()`.
- `note_shutdown()` не вызывается автоматически из `Drop`; это сделано намеренно, чтобы не
  дублировать событие при уже выполненной явной остановке.
- Generation — `u32` с wrapping; теоретическое переполнение после 2^32 рестартов/остановок не
  обрабатывается отдельно.
- Реального QA с игровым клиентом не проводилось: его выполняет владелец проекта.

## Итоговый SHA

`dcc2d8d1c2972ac5ae3b912f95c1660912ece934` — коммит реализации (код и регрессионные тесты).
Отчёт добавлен дочерним документальным коммитом; SHA текущего HEAD можно получить командой
`git rev-parse HEAD`.

## Addendum: глубокий аудит 29.11.2026

Этот документ описывает исходную реализацию `dcc2d8d`. Следующие риски из раздела «Риски и
честные ограничения» **устарели** после глубокого аудита в
[`01-resources-audit.md`](01-resources-audit.md):

- lifecycle-хуки больше не используют `debug_assert!`: запись выполняется безусловно, а
  `SessionCreated` фиксируется в конструкторе;
- `note_shutdown()` вызывается во всех трёх shutdown-путях `slrusted` и в error-путях
  перестройки мира;
- счётчики жизненного цикла переведены на `u64` с `saturating_add`, а не `u32` с wrapping;
- добавлены отдельные `plan_revision`, `world_id`, player epoch и net-id epoch. Stale-результаты
  отклоняются на стороне `Session`, а не только по одному `generation`;
- `BoundedWorkQueue` дополнительно ограничивает суммарный `size` байтовым бюджетом и поддерживает
  `clear()` / `retain_valid()`.

Итоговый статус глубокого аудита — **NOT_READY_FOR_INTEGRATION**: разделение остаётся в основном
декларативным, `SessionViews` покрывает 27 из 173 прямых полей `Session`, а параллельный
production-путь не включён. Разделы выше сохраняются как историческое описание базовой реализации.
