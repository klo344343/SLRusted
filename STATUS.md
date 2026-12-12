# SLRusted — состояние Alpha 3

Срез документации: опубликованный pre-release `0.1.0-alpha.3`, тег `alpha3-pre`, коммит `7e1afb464649c222f914185b19240b11d277fd4d` (05.12.2026). Целевая игра — SCP:SL 14.2.9. Архив исходников содержит реализации, но не полноценную историю Git и не все приватные эталоны. Полный паритет и готовность к production не заявляются.

## Alpha 5 (15.0) — серверный этап завершён, ждёт клиентской приёмки

Ветка `feature/scpsl-15.0-migration` (не опубликована; Alpha 4 и `alpha3-pre` не тронуты). Серверная часть Phase 2 закрыта: данные 15.0 переизвлечены, SCP-953 реализован полностью (slash/fox hunt/pounce/bewitch/grapple/essence/маскировки), поверхность и лифты доработаны (Gate A внутренние двери анимируются, пассажир лифта не проходит сквозь закрытую дверь), `RoleSpawnFlags` (включая новый `ShowIntroScreen`) проводится общим путём и через RA, DrivableChaosCar — серверный релей кадров. Непроверенное без оригинального клиента 15.0 помечено `CLIENT_QA_REQUIRED` ([список](CLIENT_QA_REQUIRED.md)): возврат камеры SCP-953, intro-экран, визуал grapple/ChaosCar. Детали и оставшиеся ограничения: [карта миграции](docs/15.0-migration-map.md), [заметки Alpha 5](docs/alpha5-release-notes.md).

## Как читать статусы

- **CLIENT PASS** — владелец подтвердил названный сценарий оригинальным клиентом на указанном коммите; не все варианты подсистемы.
- **SERVER TEST** — есть сообщённая проверка серверной логики или тест; факт наличия теста сам по себе не означает, что он выполнен на последней сборке.
- **IMPLEMENTED / PARTIAL** — путь существует в коде; полнота и поведение клиента требуют дополнительной проверки.
- **OPEN / EXTERNAL** — известный дефект или внешняя зависимость. Отсутствие результата не является PASS.

## Ручная приёмка и последний релиз

| Сборка | Подтверждено | Границы |
|---|---|---|
| `a201005` | CASSIE и проверенные SCP-049 ragdoll | Не все объявления/обработчики урона |
| `618bca7` | SCP-939, RA inventory, SCP-330, Logicer — проверенные сценарии | Не все варианты |
| `e7695f1` | 9/9 сценариев движения при 120 TPS | Редкие неточности без стабильного воспроизведения; не трогать принятую модель |
| `27d49d8` | SCP-127: голос из локера, анимации, досылание; дробовик 14/16 и помпа; обычная перезарядка Logicer; проверенные ragdoll | Полный Logicer с нуля и прерывание дробовика тогда не прошли |
| `a9f35cd` | Все три сценария Logicer и проверенные другие автоматические стволы | Четыре сценария дробовика отмечены FAIL; владелец уточнил оставшуюся проблему анимаций/таймингов |
| `7e1afb4` | По отчёту релиза: 8 адресных тестов дробовика, Clippy `sl-game`, строгий Windows preflight; Windows и Linux пакеты | Последний переход дробовика не принят клиентом; Linux private preflight и клиентская проверка не выполнены |

[Полный журнал приёмки](docs/alpha3-validation.md). Результаты разных SHA не складываются в доказательство полного паритета финального бинарника.

## Реализация по подсистемам

| Подсистема | Что есть в исходниках | Статус / границы |
|---|---|---|
| LiteNetLib / Mirror | Транспорт, каналы, пакеты, сериализация, World, spawn/observer/replication | IMPLEMENTED; сложные сетевые условия и много игроков не закрыты |
| Auth / Central Server | Preauth, проверка подписанных токенов, ECDH/AES-GCM, глобальные флаги, баны, отдельный listing worker | IMPLEMENTED / EXTERNAL; локальные проверки не равны официальной регистрации |
| Карта / объекты | Генерация, шаблоны, дистрибьюторы, двери, лифты, локеры, генераторы, workstations, warhead | IMPLEMENTED / PARTIAL; некоторые коллизии анимаций приближены |
| FPC | Серверный motor, waypoint, skin width, скольжение, проверка столкновений | CLIENT PASS для 9 сценариев; сохранять базу |
| LCZ doors | Извлечённые streamed curves, playback, position/rotation и применение к leaf poses | SERVER TEST / CLIENT PASS движения; другие типы могут использовать приближение |
| Предметы / урон | Inventory, item states, pickups, stats, effects, hitboxes, damage, ragdoll | IMPLEMENTED / PARTIAL; редкие случаи, временные позы и поздний вход требуют QA |
| Оружие | Automatic, revolver, shotgun, disruptor, SCP-127; отдельные модули событий, RPC, attachments | CLIENT PASS Logicer и проверенных автоматов; дробовик финального SHA ждёт QA |
| SCP-127 | Draw, ammo regen, voice collections, locker registration ordering | CLIENT PASS узкого сценария; прочие триггеры/наблюдатели/late join не полностью приняты |
| Ragdoll | Начальные сетевые данные, velocity на актуальном кадре, damage handlers | CLIENT PASS проверенных случаев; редкий выброс не доказан устранённым |
| SCP-018 | Переход контакта и прогноз полёта; дифференциальные тесты | PARTIAL; поздние отскоки, нормали и точная траектория OPEN |
| SCP-1344 | Снимки состояния визора, late join, обнаружение, очистка | IMPLEMENTED; клиентская приёмка полного сценария не установлена |
| PitDeath | Вход в PitKiller, эффект, проверка посадки, fallback, elevator squish | IMPLEMENTED; динамический Chaos transport и полная клиентская приёмка OPEN |
| SCP-1507 / SCP-939 | Модель relocation steps из roles, генерация sound ripple | IMPLEMENTED при свежих данных; точные шаги и звук клиента требуют QA |
| SCP-роли | 049/049-2, 079, 096, 106, 173, 939, 3114, 1507 и другие специальные пути | PARTIAL; существование файла/теста не означает полный порт способностей |
| Раунд, цели, waves, CASSIE | Lobby, round end, waves, objectives, termination/respawn announcements | IMPLEMENTED / PARTIAL; подтверждены отдельные сценарии CASSIE |
| Голос | `sl-game/src/voice.rs`, voice routing, intercom, radio, Mimicry paths | PARTIAL; отдельный `sl-voice` не основной runtime; проверка нескольких клиентов нужна |
| RA, config, Query | Команды, списки, разрешения, config layering/reload, console и Query | IMPLEMENTED / PARTIAL; не все команды/ключи и отказные сценарии приняты |
| SLForge | Managed .NET host, scope/dependency layout, settings, статический Rust event API, built-in modules | EXPERIMENTAL; DLL/SO loader, LabAPI/EXILED/Harmony не обещаны |
| Runtime, мониторинг | Owner thread, ресурсные границы, worker pool, clocks, scheduler, telemetry | IMPLEMENTED; режим по умолчанию sequential, ускоренные режимы отдельно экспериментальны |
| Платформы | Windows MSVC и Linux GNU x86_64 | Пакеты выпущены; последняя Linux private QA OPEN |

Ссылки на конкретные файлы и тесты: [карта кода](docs/alpha3-code-map.md). Старые матрицы — исторические срезы, не измерение процента готовности Alpha 3: [прежний STATUS](docs/history/pre-documentation-STATUS.md), [эффекты](docs/effects-full-parity-matrix.md), [команды](docs/commands-full-parity-matrix.md), [SCP](docs/scp-complete-parity-matrix.md), [инвентарь](docs/items-lifecycle-matrix.md).

## Ближайшая работа

Текущая Alpha 3 — сохранённая контрольная точка. Не начинать новый полный аудит и не переделывать принятый motor. Сначала точечно принять финальный тайминг дробовика, затем экспериментальный шкаф и контейнеры, физику объектов и воспроизводимые остаточные дефекты. См. [PLAN.md](PLAN.md) и [известные проблемы](docs/alpha-known-issues.md).
