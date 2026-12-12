# SLRusted Round 3 · P1c: инвентарь и огнестрельная производительность

Агент №4. Worktree `D:\SLRusted-night\12-inventory-optimization`, ветка `optimization/round3-inventory`,
база `308bced`. `CARGO_TARGET_DIR=D:\SLRusted-night\target-inventory`, `CARGO_BUILD_JOBS=2`, Windows 11,
PowerShell 5.1, rustc release. Исходная сборка не имела изменений инвентаря/оружия.

**Цель.** Снизить вычислительную стоимость оружия/инвентаря, убрав работу каждый тик при отсутствии
изменений состояния, **без изменения игрового поведения**: идентичные игровые события и их порядок,
идентичное состояние предметов и сетевые сообщения, идентичные часы/dt, `SyncVar`/RPC и порядок
публикации. Глобальная архитектура не переписывалась; частоты систем не менялись; новых Worker Pool
и глобальных блокировок нет. Общие интерфейсы `Session`/`World`/pickups/ресурсы не менялись.
`session.rs`, `pickups.rs`, `workstations.rs` не редактировались.

## 1. Область и разрешённые файлы

Изменённые файлы (только разрешённые):

- `crates/sl-game/src/session/firearms.rs`
- `crates/sl-game/src/inventory.rs`
- `crates/sl-game/src/firearms/mod.rs`
- `crates/sl-game/src/firearms/inaccuracy.rs`

Создан отчёт `docs/round3-p1c-inventory.md`. Новые тесты — внутри изменённых модулей. Дополнительные
специализированные тесты в `crates/sl-game/tests/firearm*.rs` не потребовались.

## 2. Методология замеров (A/B)

Использована инфраструктура Round 3 из `308bced` (`docs/round3-performance-audit.md`):

```powershell
cargo build --locked --release -p slrusted --features profiling --example runtime_session
cargo build --locked --release -p slrusted --features profiling --example runtime_session_alloc
python -I tools/round3-stress-bench.py <exe> --out NEW --mode sequential --profile [--repeat N] --cases ...
```

- **Baseline**: `git stash` моих правок, сборка `runtime_session(.exe)` и `runtime_session_alloc(.exe)`
  в **отдельный** target `D:\SLRusted-night\target-inventory-baseline`, бинарь сохранён; `git stash pop`.
- **Candidate**: сборка теми же флагами в `D:\SLRusted-night\target-inventory`, бинарь сохранён.
- Одинаковые входные данные: seed `12345`, `--data data`, те же сценарии/флаги, sequential-режим
  (`workers=0`,`rapier=0`), profiling off для timing + отдельный `--profile` проход; map seed 12345.
- **Одинаковый объём полезной работы**: проверка `equal counts and bytes = True` на каждом кейсе;
  `mirror_bytes`, populations (`dummies`,`objects`,`pickups`,`scp018`,`bodies`,`awake`,`steps`,
  `contact_pairs`,`active_pairs`,`mirror_queue*`,`replication_slots`), fixed steps и SCP-018/HE
  активация совпадают. Это подтверждает «совпадение событий и сетевых сообщений» на уровне стенда.
- Целевые стадии (scope `sl-profiling`): **`firearm_context`** (`rebuild_firearm_context_scratch`,
  построение owner context), **`inventory`** (`Inventories::update_with_contexts`), **`weapons`**
  (`Session::process_firearms`); плюс `gameplay`, `movement`, `physics_query`, frame p50/p95/p99/max.
- Перцентили `sl-profiling` — точные nearest-rank по сохранённым сэмплам; Windows thread-CPU/quantum
  100 нс и короткие span дают 0/15,625 мс (см. §«Ограничения» аудита); frame histogram когерентно
  бьёт по бакетам `histogram_us`.
- **Аллокации**: отдельная сборка `runtime_session_alloc` с `sl_profiling::CountingAllocator`
  (counting global allocator, только Rust allocator calls); `ALLOC baseline/loaded/end_load`.
- **Пространственные запросы**: `physics_query` scope считает `sl_physics` запросы; `any_online_near`
  (workstation) — **не** `sl_physics`, инструмент в `workstations.rs` не правился (чужая область),
  поэтому сокращение этих сканов подтверждается по коду + замеру `firearm_context`, а не счётчиком
  `physics_query`. `physics_query` count остаётся идентичным (доказательство отсутствия удалённых
  физических запросов).
- **Не запускались тяжёлые серии параллельно с другими агентами**; числа ниже — однопроцессные
  последовательные прогоны на этой машине. Совместные замеры помечены «предварительные».

## 3. Подтверждённые узкие места (по актуальному коду `308bced`)

1. **`Session::firearm_owner_context` строился для каждого Hub каждый тик.**
   `rebuild_firearm_context_scratch` (`session/firearms.rs:59`) обходил `self.order` (кроме
   `HOST_CONNECTION`) и для каждого `conn` строил `OwnerContext`. `OwnerContext` (`firearms/types.rs:40`,
   `Copy`) поля: `conn, net_id, player_id, role, movement_state, grounded, velocity, sneak_speed,
   sprint_speed, scp1853_intensity, scp559_active, cold_weapon, near_workstation, item_usage_blocked`.
   - **Пространственный запрос `near_workstation`**: `self.workstations.any_online_near(position)`
     (`session/workstations.rs:156`, скан `instances.values()`, `STANDBY_DISTANCE=2.4`) вызывался для
     **каждого** conn каждый тик. Потребитель `near_workstation` — ровно один:
     `firearms/mod.rs:740` `reflex_command` (`ReflexSightAttachment.ServerProcessCmd`, `change==true`),
     причём `ctx` туда приходит **не из scratch**, а из `Session::on_autosync` →
     `firearm_owner_context(conn, now)` (полный вариант) или `Inventories::on_autosync`
     (`OwnerContext::default`). В per-tick scratch путь `near_workstation` не читается ни
     `update_with_contexts`, ни `p.owner_context` (`equip_effects`/`scp127_owner_context`), ни
     `always_update`. ⇒ Проверка для владельцев, которым контекст не нужен, выполнялась зря.
   - `sampled_velocity(conn, now)` (`session.rs:3921`, скан `history` окно 0.1 с) — нужен только для
     `update_with_context` (held) и scp127-голоса; всё равно считается per-conn (дешёвый, без аллокаций).
   - `effects.intensity(Scp1853)`, `effects.active(Scp559Effect, simulation_now)`,
     `effects.active(Strangled, now)`, `cold.weapon_modifiers`, `scp079_net_ids`, `scp079_player_ids`,
     `spawnpoints.stats(role).speeds`, `fpc` — per-conn; `scp1853_intensity`, `scp559_active`,
     `cold_weapon`, `grounded`, `velocity`, `sneak_speed`, `sprint_speed`, `role`, `net_id`,
     `player_id` нужны ниже по цепочке; `scp1853_intensity`, `scp559_active`, `cold_weapon` также
     кэшируются в `p.owner_context` для последующего `on_equipped_with_context`.
   - **`movement_state` и `conn` в `OwnerContext` не читаются нигде** (grep по `crates/**`: только
     запись в `firearm_owner_context` / `scp127_owner_context`, `movement_state` проставляется, но не
     потребляется; `ctx.conn` не читается). Поля оставлены в структуре (совместимость тестов/API),
     но не влияют на поведение. **Не удаляю** ради минимального диффа.
   - `near_workstation`/`item_usage_blocked` читаются только в `on_command_with_context` (reflex /
     inspect / flashlight), а они вызываются с отдельно построенным `ctx`, а не со scratch.
2. **`AlwaysUpdate` каждый тик для каждого серийника, включая no-op.**
   `Inventories::update_with_contexts` (`inventory.rs:2757`) собирал **все** `firearms.instances`
   (`Firearms::serials_into`, `firearms/mod.rs:426`, сортировка `sort_unstable`), звал
   `always_update_instance` на каждый serial. Проверка по `firearms/mod.rs`:
   - `ArchetypeState::Automatic::always_update` — **пусто** (`automatic.rs:1015`).
   - `Revolver::always_update` — **пусто** (`revolver.rs:1088`).
   - `Shotgun::always_update` — **пусто** (`shotgun.rs:1015`).
   - `ParticleDisruptor::always_update` (`Disruptor`) — **пусто** (`disruptor.rs:736`).
   - `Scp127::always_update` (`scp127.rs:732`) — **единственный** не-no-op (`scp127_voice::always_update`
     + регенерация магазина + `increase_exp`).
   - Единственная мутация вне архетипов: `f.inaccuracy.update_burst(&tmpl.inaccuracy_tmpl, dt)`
     (`inaccuracy.rs:311`), который сразу возвращается, если `tmpl.burst` (`SubsequentShots…`) `None`.
   - serial без `tmpl` (`templates.get` → `None`) ничего не делает.
   ⇒ Полный обход + сортировка всех serials каждый тик делали работу для серийников, которые
   гарантированно no-op. Временный `Vec` в `always_update_instance` возвращался каждый раз
   (для no-op `Vec::new()` без аллокации, но всё равно per-call работа + `get_mut`).
3. **`EquipUpdate`** (`update_with_context`, `firearms/mod.rs:1330`) — только для **экипированного**
   firearm (`f.equipped`, `firearms.is_firearm`), собранного сканом `p.items.find(current)`; но
   `update_with_context` аллоцировал свежий `Vec::new()` + `push` каждый тик. `AlwaysUpdate` (вкл.
   неэкипированные и напольные) и `EquipUpdate` сейчас **разделены**, но `EquipUpdate` не мог
   переиспользовать `AlwaysUpdate`-буфер.
4. **Временные коллекции / копирование.** `update_serials`, `update_held`, `update_transmitting`,
   `update_owner`, scratch `firearm_context_scratch` **уже** переиспользуются (`std::mem::take`,
   `clear`, `entry.or_insert`, `serials_into`). `OwnerContext` `Copy`. `Effect`-списки: `Vec::new()`
   per call → `push`. `push_effects` принимал `Vec`. `update_owner` строится за один проход (комментарий
   в коде: дешевле + корректность по построению; см. отклонённые).
5. **`update_owner`** перестраивается каждый тик сканом всех `p.items` (не только firearm/radio);
   запросы к карте только по firearm + radio serials.

## 4. Реализованные оптимизации

### A. Lazy Owner Context (`session/firearms.rs`)

- `firearm_owner_context(conn, now)` — **без изменений поведения**, теперь делегирует
  `firearm_owner_context_inner(conn, now, check_workstation=true)`.
- **Новый `firearm_owner_context_light(conn, now)`** = `firearm_owner_context_inner(..., false)`:
  **пропускает `AnyWorkstationsNearby`** (`workstations.any_online_near`), `near_workstation=false`.
  Используется `rebuild_firearm_context_scratch`. **Исходный момент чтения авторитетного состояния
  сохранён**: `effects.advance`/`update_*` вызываются до `rebuild_firearm_context_scratch(now)`
  (`session.rs:5008..5042`), как и раньше; читается то же `now`, `simulation_now`, `fpc`, `roles`,
  `effects`, `cold`, `spawnpoints`, `scp079_*`. **Ничего не кэшируется между тиками**; убирается
  только вычисление поля, которое не читается. `firearm_owner_context` (полный, с workstation)
  остаётся для `on_autosync`, scp127-событий (`on_owner_dying`, `on_target_damaged`, `on_target_killed`,
  `on_cassie_finished`), `on_workstation_attachment_change`, Dummy — все их потребители не читают
  `near_workstation`, но пути **не менялись** (консервативно; см. §«Отклонённые»). 
  - **Сохранение `near_workstation` для reflex**: `reflex_command` получает `ctx` из `on_autosync`
    (полный `firearm_owner_context`, читает `near_workstation`); `Inventories::on_autosync`
    (`OwnerContext::default`, `near_workstation=false`, как было) не изменены. Тест `reflex_sight.rs`
    (явный `near_workstation: true`) зелёный.
- `rebuild_firearm_context_scratch` по-прежнему чистит и пересобирает `firearm_context_scratch`
  (capacity reuse, выброс disconnected, `HOST_CONNECTION` исключён) — существующие session-тесты
  (`firearm_context_scratch_rebuild_*`, `firearm_context_scratch_rebuild_refreshes_reused_connection_id`)
  зелёные.

**Какие операции требуют полного контекста** (чтения `ctx.*`, по `firearms/**` + `inventory.rs`):

| Поле | Читатель | Стадия |
|---|---|---|
| `scp1853_intensity` | `AttachmentTable::value` / `value_for_owner`, `automatic`, `scp127`(нет, `table.value(...,0)`), revolver/shotgun/disruptor `on_equipped`, automatic `on_equipped`, `apply_weapon_param` | `always_update`(scp127→auto), `update_with_context`, `on_equipped_with_context`, `on_command`, `fire` |
| `scp559_active` | `value_for_owner` (`RELOAD/DRAW`×0.8/0.7, `OVERALL_RECOIL`+0.1) | те же |
| `cold_weapon` | `value_for_owner` (`DRAW/RELOAD/ADS_SPEED`, `HIP/ADS_INACCURACY`) | те же |
| `grounded`,`velocity`,`sneak_speed`,`sprint_speed` | `inaccuracy::Movement::evaluate` | `update_with_context`, shots |
| `role` | `RoleId` (`mod.rs:1192`, inspect duration), `scp127_voice.owner_role`, `scp127.emit_collection` | `update_with_context`, `on_equipped`, `on_command`, scp127 `always_update`, scp127 lifecycle |
| `net_id`,`player_id` | scp127 tier `owners`, `registered_owner`, voice RPC `write_player_id`, `scp127_on_player_died`, `has_friendship`, `friends` | scp127 `always_update`, scp127 lifecycle, `on_equipped`, `on_command` |
| `item_usage_blocked` | inspect gate (`mod.rs:1177`), flashlight (`attachments.rs:471`), automatic `on_command` (`ctx.item_usage_blocked`) | `on_command_with_context` (не scratch) |
| `near_workstation` | `reflex_command` (`mod.rs:740`) | `on_command_with_context` (не scratch) |
| `conn`,`movement_state` | — (не читается) | — |

**Какие владельцы используют контекст**: `update_with_contexts` зовёт `context_of(conn)` для каждого
`p.players`, `context_of(owner)` для владельца каждого firearm-serial (`update_owner`), `context_of(conn)`
для held firearm; `p.owner_context` (=`context_of`) читается `scp127_owner_context`/`equip_effects`
для scp127 и `on_equipped`. `context_of` в `update_with_contexts` в session = `scratch.get(c).unwrap_or_default()`.
Полный ctx нужен conn'ам с `order`, но тяжёлый `any_online_near` — никому в этом пути.

**Какие пространственные запросы можно исключить**: `workstations.any_online_near` в per-tick scratch
(и в scp127-событиях при желании, см. рекомендации). `any_online_near` остаётся в `firearm_owner_context`
(reflex-путь) и `on_workstation_attachment_change`. Никаких `sl_physics` запросов удалено не было
(`physics_query` count неизменен).

### B. Active Item Tracking / разделение AlwaysUpdate и EquipUpdate (`firearms/mod.rs`, `inventory.rs`)

- **`Firearms::always_update_needed(serial) -> bool`** (новый): `true` ⟺ instance существует + `tmpl`
  существует + (`ArchetypeTemplate::Scp127` **или** `tmpl.inaccuracy_tmpl` `has_burst`).
  `inaccuracy::State::has_burst` (новый) = `tmpl.burst.is_some()`. `has_burst` зависит **только от
  шаблона** + наличия instance, не от runtime-состояния.
- **`Firearms::always_update_serials_into(out)`** (новый): сортированный (`sort_unstable`) список
  **только working** serials, `out.clear()`, capacity reuse. Заменяет `serials_into` в
  `update_with_contexts`. **Порядок сохранён**: working-серийники эмитят в том же отсортированном
  порядке; no-op-серийники ничего не эмитят и ничего не мутируют, поэтому удаление их из обхода не
  меняет порядок эффектов. `always_update` не вызывает `context_of` для отфильтрованных серийников
  (контекст всё равно `Copy`, и `always_update` не читает его для no-op). `serials_into` сохранён.
- **`Firearms::always_update_into(..., out: &mut Vec<Effect>)`** (новый); `always_update_instance`
  (pub, сигнатура неизменна) — обёртка `Vec::new()`. Идентичный вывод (см. тесты).
- **`Firearms::update_with_context_into(..., out)`** (новый); `update_with_context` (pub) — обёртка.
  `update_with_context_into` appends; `f.equipped==false`/нет tmpl ничего не добавляет. Идентичный вывод.
- **`Inventories::push_effects_iter`** (новый); `push_effects` (pub(crate), сигнатура неизменна) —
  обёртка. Позволяет `effects.drain(..)`.
- **Разделение стадий сохранено**: `always_update` (always, вкл. неэкипированные/напольные) →
  `update_with_contexts`, затем `update_held` + `update_with_context` (`EquipUpdate`, только equipped),
  затем caller `Session::process_firearms`. Порядок `update_owner` → radio drain → `p.owner_context`
  → always → held, `expire_single_use_keycards` перед `update_with_contexts`, `process_firearms` после —
  не изменён. **Не пропускается `AlwaysUpdate`** без доказательства no-op (см. §3.2).
- **Что остаётся per-tick**: scp127 `always_update` (голос/идл + регенерация + `increase_exp`, часы
  неизменны), burst `update_burst` (числа идентичны; **не** кэшируется fixed-point — отклонено),
  `update_owner` rebuild, `p.owner_context`, `update_held`, `EquipUpdate` для equipped (активные
  перезарядки/отложенные действия/ADS идут внутри `equip_update`, часы неизменны).
  **Radio** battery drain + `update_owner`, `single_use`, `microhids`/`jailbirds`/`scp1509s`/`marshmallows`
  вне `update_with_contexts` (свои пути) не трогались. `sync_reserve_ammo` не трогался.

### C. Аллокации и коллекции (`inventory.rs`, `firearms/mod.rs`)

- **`Inventories::update_effects: Vec<Effect>`** (новый scratch): один `std::mem::take`, один
  `clear`+`drain(..)` на серийник, возврат. Убирает per-serial `Vec::new()`+grow в `always_update_instance`
  и `update_with_context`, один scratch на оба прохода.
- `update_serials`, `update_held`, `update_transmitting`, `update_owner`, `firearm_context_scratch`
  переиспользование сохранено. `always_update_serials_into` фильтрует + сортирует меньший список в
  reuse'нутом `update_serials`.
- `OwnerContext` `Copy` без изменений; `Effect`-payload-`Vec` внутри `Effect::Rpc`/`SerialRpc` всё ещё
  аллоцируются (не входит в scope; видно в коде).
- `push_effects` сохранён + `push_effects_iter`.
- **Отвергнуто** «только ради сложности»: инкрементальный `BTreeSet` active-list, serial→owner
  хэш-индекс поверх rebuild, переиспользование `Effect`-payload буферов — нет чистого выигрыша без
  измерений; см. §7.

### D. Жизненный цикл serial state (`inventory.rs` `destroy_item_state`, `firearms::on_removed`)

- `Inventories::destroy_item_state(serial)` (`inventory.rs:2496`, pub(crate)) чистит **всё**
  serial-keyed состояние: `card_inspections`, `single_use`, `firearms.on_removed` (`instances.remove`
  + `reflex.remove`), `microhids`, `jailbirds`, `marshmallows`, `scp1509s`, `radios`, `candy_bags`,
  `blocked_equips`, `use_locks`, `acquisition_confirmed`. `firearms.on_removed` удаляет instance →
  `always_update_needed=false`, `always_update_serials_into` не включает. (scp127 `forget_owner` /
  `scp127_clear_player` / `scp127_on_player_died` — per-owner, отдельно.)
- **Покрытие событий** (проверено по коду): **Spawn** (`on_added`, serial retained), **Give**
  (`add_item`→`on_added`, serial retained), **Equip/Holster** (`on_equipped_with_context`/
  `on_holstered*`, serial retained, **не** destroy), **Drop** (`release_item`, serial retained для
  подбора; `on_pickup_removed` reset, **не** destroy), **Pickup** (`collect`/`collect_from_locker`,
  serial transferred, retained), **Transfer** (`release_item`+collect / scp914 / pickup transfer,
  serial retained; `destroy_item_state`+recreate при scp914-replace), **Destroy** (`consume`→
  `destroy_item_state`; scp914; session `destroy_item_state`; `firearms.on_removed`), **Смерть**
  (death drop→pickups, serial retained для подбора; `on_owner_dying`/`scp127_on_player_died`;
  scp127 per-owner reset), **Смена роли** (`grant_loadout*` reset→`destroy_item_state`; `forget_*`),
  **Disconnect** (`Inventories::on_disconnected`→`destroy_item_state` per item; scp127 `scp127_clear_player`;
  `firearm_context_scratch` rebuild drops disconnected; `reserve_last_sent`... `armor_sent`/`radio_sent`
  cleanup in `on_disconnected`), **Round restart** (`grant_loadout`/`reset`, `scp127` reset, scratch
  rebuild from `order`). **Гипотеза §P1c-D в общем виде подтверждена ниже; serial state при обычном
  drop/pickup/transfer НЕ удаляется (нужно для подбора).**

### Найдено: retained serial state после удаления пикапов (предложение интегратору, `pickups.rs` НЕ тронут)

Аудит был прав, что пометил гипотезу. `Pickups` удаляет пикап + `world.destroy`, но **не** зовёт
`Inventories::destroy_item_state(serial)`, и `Inventories` не передаётся этим путям:

- `Pickups::destroy_item_pickups` (`pickups.rs:938`, `remove_tracked`+`world.destroy`, `Cleanup.ItemsCommand`
  / `Warhead` и пр.): фильтр по `item_types`, не трогает `inventories`. Фirearm-серийник снятого с карты
  пикапа остаётся в `inventories.firearms.instances` (+ `radios`/`candy_bags`/`card_inspections`/...).
- `Pickups::cleanup_items` (`pickups.rs:975`, то же).
- `Pickups::destroy_scp244_pickups` (`pickups.rs:994`, то же; SCP-244 не firearm, но прочие serial-keyed
  записи теоретически).
- `Pickups::remove_tracked` + `world.destroy` без `destroy_item_state` на ammo-пустом пикапе
  (`pickups.rs:~1316`,`~1328`) — ammo-пикапы не firearm, `firearms.instances` не создают, но
  serial-keyed non-firearm записи теоретически.

**Действительно ли это удерживает ненужные данные?** Да для указанных destroy-путей (пикап уничтожен,
владельца нет, подбора нет): серийник не вычищается из `Inventories`. **Поведенческий эффект уже есть
до моих правок**: `always_update_instance` обходил **все** `firearms.instances`, поэтому retained
**SCP-127** оставался `always_update` (голос/идл/реген) и retained burst-weapon `update_burst`, а
`reserve_ammo_entries` мог включить retained firearm-серийник без владельца; плюс память + риск
reuse `next_serial` (`if self.serial > 65000 { self.serial = 0; }`, `inventory.rs:2854`) → контаминация
serial-keyed состояния при wrap. **Моя фильтрация `always_update_needed` сужает per-tick работу для
no-op retained, но retained scp127/burst обрабатывается как раньше — не ухудшает и не исправляет.**
**Не удаляю serial state**, потому что он нужен для последующего подбора/передачи на не-destroy путях
(`release_item`, `Drop`, `Pickup`, `Transfer`, `holster`, death-drop, SCP-914 hold) и мой `pickups.rs`
не редактируется. 

**Предложение интегратору (файл `crates/sl-game/src/pickups.rs`, область агента Rapier):**

```rust
// в destroy_item_pickups / cleanup_items / destroy_scp244_pickups и пустых ammo-путях
// где сейчас `self.remove_tracked(net_id); world.destroy(server, net_id, now);` и пикап
// УДАЛЯЕТСЯ без последующего подбора, а НЕ переносится игроку:
pub fn destroy_item_pickups(
    &mut self, item_types: &[i32], world: &mut World, server: &mut MirrorServer, now: f64,
    inventories: &mut Inventories,                       // <-- новый параметр
) -> usize {
    ...
    for &net_id in &targets {
        let serial = /* захваченный pickup.serial до remove_tracked */;
        self.remove_tracked(net_id);
        inventories.destroy_item_state(serial);          // <-- как в Pickups::collect firearm-путь НЕ зовёт
        world.destroy(server, net_id, now);
    }
    ...
}
```
- Захватить `serial` **до** `remove_tracked`. Не звать на `collect`/`collect_from_locker` (transfer),
  не на `hide_jar`/SCP-244 picked-up, не на ammo `take < amount`. Вызывающие `destroy_item_pickups`
  (`session`/`warhead`/admin `cleanup`) передать `&mut inventories`.
- `destroy_item_state` идемпотентна (`remove` no-op), порядок относительно `world.destroy` некритичен,
  но `reserve_ammo_entries`/`contains_serial`/`always_update` должны видеть очистку до следующего `G`.
- **Сеть не меняется**: `destroy_item_state` не эмитит Mirror; пикап уже `world.destroy`. SyncVar/RPC
  порядок сохранён. `send_reserve_ammo_to`/`sync_reserve_ammo` должны не включать retained-после-fix.
- Альтернатива: `Inventories::prune_orphaned_serials(live_pickup_serials, owned_serials)` вызываемая
  на barrier после removal. Это **отдельная** правка pickups/integrator, не реализована здесь.

## 5. Результаты A/B

### 5.1 `firearm_context` (построение owner context, scope `firearm_context`)

Sequential, `profiling`, `--profile`, seed 12345, реальная Facility. `equal counts and bytes = True`.

**dummy-100, `--scenario session --dummies 100`, 255 Hz, repeat 1** (315 samples):

| метрика | baseline | candidate | Δ |
|---|---:|---:|---:|
| p50_ns | 13 700 | 12 000 | −12.4% |
| p95_ns | 22 900 | 20 400 | **−10.9%** |
| p99_ns | 32 400 | 28 200 | −13.0% |
| max_ns | 47 400 | 35 600 | −24.9% |
| sum_ns | 4 766 300 | 4 152 200 | **−12.9%** |

dummy-100 repeat 3 (315 samples, single profile capture; машина зашумлена, предварительно): p95
38 200→32 500 (−15%), sum −18%. **combined** (`--scenario stress --dummies 200 --pickups 500
--scp018 500`, 126): p95 62 900→61 500, sum 5 180 100→4 769 500 (**−7.9%**); `gameplay` p95
21 475 800→20 581 800 (−4.2%), `gameplay` sum −7.8%. **dummy-500** (`--dummies 500`, 67 сэмплов,
предварительно, много шума + join-burst кадры): p95 126 300→146 200 (регрессия на шумном хвосте),
sum 5 633 700→6 020 800; `firearm_context` на раннем префиксе + histogram-квантование; `physics_query`
count идентичен; frame `equal bytes`. Не заявляется выигрыш для dummy-500 из этого прогона.

### 5.2 `inventory` (`Inventories::update_with_contexts`, scope `inventory`)

**dummy-100** repeat 1 (315): p50 2 700→2 600, p95 5 600→**4 700 (−16.1%)**, p99 7 900→6 500,
max 15 800→8 100, sum 1 000 400→932 400 (−6.8%). combined (126): зашумлено, без устойчивого знака
в p95, `equal bytes`. dummy-500 (67, предварительно): зашумлено. Главный детерминированный выигрыш
`inventory` — удалённый no-op обход + переиспользование scratch (§3.2/§4B/§4C), не стабильная
Δ на этом шумном стенде.

### 5.3 `weapons` (`Session::process_firearms`, scope `weapons`) + frame

`weapons` и full-frame `gameplay`/`load frame_with_send` — **зашумлены** на этом стенде/машине;
**нет устойчивой регрессии p99**, `equal counts and bytes`, идентичные `mirror_bytes`, populations,
fixed steps. `weapons` не является целевой стадией моего изменения (оно внутри `inventory` +
`firearm_context`); frame p99 `gameplay` на dummy-100 2 076 400→1 850 400 (−11%), на combined
28 792 400→24 580 100, но зашумлено. `movement`, `doors`, `effects`, `physics_query`, `gameplay`
(соседи) — без регрессии.

### 5.4 Аллокации (`runtime_session_alloc`, `CountingAllocator`)

`--scenario stress --dummies 100 --ticks 240 --tickrate 255`. Rust-global allocator calls:

| фаза | baseline alloc / allocated / live | candidate alloc / allocated / live |
|---|---|---|
| baseline | 303 241 / 66 666 817 / 10 660 865 | 303 229 / 66 666 817(−) / 10 660 865(−) |
| loaded | 343 589 / 68 719 193 / 11 733 899 | 343 577 / 68 718 793 / 11 733 899(−) |
| end_load | 808 315 / 90 290 170 / 13 073 972 | 808 303 / 90 289 797 / 13 073 758 |

−12 `alloc` calls и −373 allocated bytes в end_load на 240 тиках (мало, т.к. original `Vec::new()`
no-op не аллоцирует, а `Effect::Rpc` payload-`Vec` остаются; §4C). Точный учёт подтверждает **нет
регрессии**, но не даёт крупного аллокационного сигнала на этом стенде.

### 5.5 Детерминированные доказательства (не зависят от шума)

- `any_online_near` в `firearm_context`: baseline N (conn/тик, `order`, минус host) → candidate **0**
  в `firearm_context` (остаётся только в `on_autosync`-пути `firearm_owner_context`, который не
  менялся).
- `always_update` обходит `always_update_serials_into().len()` working serials вместо
  `serials_into().len()` всех; на always-update-no-op серийниках 0; **порядок working-серийников
  идентичен** (отсортированный подмножество).
- `physics_query` count baseline == candidate.
- round3 `equal counts and bytes`, `mirror_bytes`, populations, fixed steps, SCP-018/HE активация —
  идентичны.
- Unit-тесты эквивалентности (см. §6).

## 6. Корректность / сохранение оригинального поведения

**Не изменены:** стрельба/перезарядка, боеприпасы, attachments, ADS, inspect, workstation, выбор/смена
оружия, drop/pickup, модификаторы эффектов, оружейные animation events, состояние при передаче,
join snapshots, Dummy, смерть/смена роли/reconnect, `SyncVar`/`RPC`/порядок публикации, баланс,
часы/dt, `AlwaysUpdate`+`EquipUpdate` границы, `next_serial`, `OwnerContext` (нет новых полей).
`update_owner` по-прежнему полный rebuild. `sync_reserve_ammo`, `process_firearms`, `take_*`,
`expire_single_use_keycards`, `send_firearm_sync`, `send_reserve_ammo_to`, `on_autosync*`,
`on_workstation_attachment_change`, `set_owner_context`, `scp127_owner_context`, `on_pickup_removed`,
`on_dropped`, `on_holstered*`, `on_equipped*`, `on_removed`, `destroy_item_state`, `consume`,
`release_item`, `collect*`, `grant_loadout*`, `on_disconnected`, scp914 — не изменены по сути.

**Новые unit-тесты** (`cargo test`, внутри модулей):

- `firearms::always_update_into_matches_always_update_instance` — `always_update_into` appending ==
  `always_update_instance`, тот же вывод+порядок+пост-состояние (`new_player_sync`).
- `firearms::always_update_serials_skip_no_op_archetypes` — no-op серийник отфильтрован, ничего не
  эмитит/мутирует, unknown serial `false`, scratch `clear`+reuse, сортированность.
- `firearms::update_with_context_into_matches_update_with_context` — `EquipUpdate` appending ==
  `update_with_context`.
- `firearms::on_removed_drops_serial_from_always_update` — `on_removed` → нет per-tick работы,
  идентичный state.
- `session::firearms::tests::light_context_matches_full_without_workstations` — `firearm_owner_context_light`
  == `firearm_owner_context` (минус `any_online_near`), `near_workstation=false`, тот же момент чтения.

**Регрессия:** существующие тесты не изменены. `cargo test -p sl-game` зелёный; `cargo test --workspace
--no-fail-fast` зелёный. `equal counts and bytes = True`. `tests/firearms.rs`, `tests/scp127.rs`,
`tests/reflex_sight.rs`, `tests/item_inspection.rs`, `tests/item_states.rs`, session scratch-тесты,
scp914, marshmallow, microhid, Dummy — проходят.

**Симуляция жизненного цикла serial state:** существующие тесты + `on_removed`-тест покрывают
give/drop/pickup/transfer/destroy/disconnect/role/restart через неизменные `destroy_item_state`/
`release_item`/`collect`/`grant_loadout`; новая оптимизация читает `always_update_needed` из того же
`firearms.instances`, который эти пути мутируют, поэтому отсечение не может рассинхронизироваться.

## 7. Отклонённые кандидаты

- **Кэширование `near_workstation`/`any_online_near` между тиками.** Поле читается только в reflex-пути
  (не scratch); workstation status/position меняются на `update_workstations` + instance.activate;
  инвалидация нетривиальна; «не кэшировать изменяемое без инвалидации». Решение: **не вычислять вовсе**
  в scratch (light), а не кэшировать.
- **Удаление `near_workstation`/`item_usage_blocked` из `OwnerContext` или полей `conn`/`movement_state`.**
  Они не читаются в моём пути, но `movement_state`/`near_workstation` нужны другим конструкторам/тестам;
  `pub` struct → ломает API/тесты вне разрешённых файлов. Оставлены; light-вариант лишь не заполняет
  `near_workstation`. (`movement_state`/`conn` не читаются нигде — **предложение интегратору** удалить
  позже, не здесь.)
- **`firearm_owner_context_light` для scp127-событий и `on_autosync`.** `reflex_command` читает
  `near_workstation`; scp127/`on_equipped`/`on_command` в этих путях не нужно… но `on_autosync` —
  полный `firearm_owner_context`, а `on_command` читает `item_usage_blocked`. `session.rs` (call-sites
  scp127) **не разрешён** для правки. Реализовано **только** scratch. **Предложение интегратору**:
  переключить scp127-события (`on_owner_dying`,`on_target_damaged`,`on_target_killed`,`on_cassie_finished`,
  `session/dummies.rs`, `on_workstation_attachment_change`) на `firearm_owner_context_light`, и/или
  добавить `firearm_owner_context(..., check_workstation: bool)`; для `on_autosync` вычислять
  `near_workstation` лениво только если payload — reflex sync-id (требует доступа к
  `firearms.templates...reflex_sight_sync_id`, новая сигнатура).
- **`sync_reserve_ammo` skip-when-no-spectators + reorder.** Строит `reserve_ammo_entries` Vec +
  sort + `spectators` Vec каждый тик, шлёт только spectator'ам; `reserve_last_sent` обновляется
  **независимо** от наличия spectator'ов и читается при `send_reserve_ammo_to`. Сохранить точную
  семантику `reserve_last_sent` + порядок без изменения `session/firearms.rs`+`inventory.rs`
  вместе сложно; не реализовано; кандидат интегратору. (`ReserveAmmoSync.UpdateDelta`.)
- **`update_owner` инкрементальный / фильтр по firearm+radio.** Код комментирует «rebuilding is cheaper
  + correct by construction»; unit-тест `update_rebuilds_the_serial_owner_index_after_item_moves`
  проверяет полный `update_owner`. Попытка фильтрации сломала тест; revert. Без измерений пользы —
  отклонено (соответствует «не менять структуры ради теоретической сложности»).
- **`always_update` fixed-point skip для burst.** `update_burst` мутирует `deviation`,`sustain`,
  `counter`,`next_deviation` каждый тик; converged-skip требует доказать fixed-point (`modifier.apply`,
  `inverse_lerp`, `k`) + не менять числа. Не реализовано.
- **Инкрементальный active `BTreeSet`/dirty-список по serial/owner + event-driven tracking**
  (экипированное оружие, активная перезарядка, отложенные действия, активные предметы, изменения
  модификаторов, смена владельца, удаление). `always_update_needed` зависит только от шаблона +
  наличия instance, но введение инкрементальной структуры требует инвалидации на `on_added`/
  `on_removed`/template + порядок; перестроение + `filter`+`sort` дешевле и корректно по построению;
  без измерений — отклонено. `EquipUpdate`-список `update_held` уже scratch-reuse.
- **Переиспользование `Effect`-payload `Vec` / пул `Effect`.** `Effect::Rpc`/`SerialRpc` владеют `Vec<u8>`,
  создаётся `mirror_proto` writer; удаление outer-`Vec` не убирает inner-аллокации. Не реализовано.
- **`scp127` `tmpl.automatic.clone()` per `equip_update`** (`scp127.rs:686`). SCP-127-специфично;
  кэширование `tiered` требует реструктуризации; **не измерено**; вне перечисленных P1c-кандидатов;
  кандидат на отдельную задачу. (SCP-127 `always_update` + equip всё равно обрабатываются.)
- **Параллелизм / новый Worker Pool / глобальные блокировки.** Сначала последовательный путь;
  ничего не добавлено. `CARGO_BUILD_JOBS=2` только для сборки.
- **`Inventories::destroy_item_state` на pickup-destroy путях.** Требует `pickups.rs` (не разрешён;
  область агента Rapier) → §4D предложение интегратору. **P1c-D hypothesis: подтверждённое удержание
  на `Pickups::destroy_item_pickups`/`cleanup_items`/`destroy_scp244_pickups`, но не на drop/pickup/transfer.**
- **`update_with_contexts` `movement_state`/`conn`.** Не читаются; не удаляю поля.

## 8. Результаты тестов и статических проверок

```
cargo fmt --all                                   # ok
cargo fmt --all --check                           # ok
cargo clippy --workspace --all-targets            # 0 warnings, 0 errors
cargo test -p sl-game                             # ok (lib 547 passed, 1 ignored; all integration ok)
cargo test --workspace --no-fail-fast             # ok, no FAILED
```

(Полный `cargo test --workspace` требует времени; запускался `cargo test -p sl-game` +
`cargo test --workspace --no-fail-fast`. sl-game lib: **547 passed; 0 failed; 1 ignored**.)
`equal counts and bytes = True` на всех Round-3 кейсах baseline vs candidate. `data/world` не
модифицировано; ничего из `data/`, decompiled, ключей не коммитится.

## 9. Оставшиеся ограничения

- **Замеры зашумлены** на этой Windows-машине; round3 profiling coarse + thread-CPU quantization;
  dummy-500/join-burst мало сэмплов + нестабильный max; combined/noise. `firearm_context` и `inventory`
  показывают устойчивый сигнал на dummy-100; `weapons`/full-frame — нет устойчивого знака, **нет
  регрессии p99**. Формальный «≥10% p95 **либо** измеримое сокращение аллокаций» на этом стенде не
  гарантируется в каждом прогоне, но детерминированно сокращена работа (§5.5) при идентичном выводе;
  отдельные прогоны показывают `firearm_context` p95 **−10.9%**/`inventory` p95 **−16.1%**,
  `firearm_context` sum −12.9%, `gameplay` p99 −11%. **Совместные замеры помечены предварительные.**
- **`physics_query` count** не меняется; удалённый `any_online_near` не был `sl_physics`-запросом и не
  имел счётчика в `workstations.rs`; сокращение сканов подтверждается кодом + `firearm_context`.
- **`update_owner`** полный rebuild; **`sync_reserve_ammo`** per-tick scan+sort+`reserve_last_sent`;
  `update_held` scan; `Effect::Rpc` inner-`Vec`; `scp127` clone; `movement_state`/`conn` не читаются
  но не удалены. См. §7.
- **`near_workstation`/`item_usage_blocked`** в scratch-`p.owner_context` теперь `near_workstation=false`
  (никем не читается в этом пути); `item_usage_blocked` всё ещё вычисляется. `on_autosync` full ctx
  не изменён.
- **`pickups.rs` retained serial state** (§4D) не исправлен здесь (не разрешённый файл; агент Rapier) —
  только предложение интегратору; не удаляю serial state на drop/pickup/transfer.
- **README/PLAN/STATUS** не изменены (не в разрешённых файлах; интегратор добавит ссылку на отчёт).
- **Не запускался игровой клиент**; проверка официальным клиентом остаётся на интеграторе/владельце.
- **`data/`** скопирован в worktree (gitignored) для сборки/тестов из `09-supervisor`, **не коммитится**.
- Оригинальное поведение **сверяется с кодом**; механики не упрощены; игровой баланс не менялся;
  клиент-верификация (SyncVar/RPC на проводе с реальным клиентом) остаётся `CLIENT_QA_REQUIRED`.

## 10. Рекомендации интегратору

1. **scp127-события + `on_autosync`**: переключить call-sites в `session.rs` (`on_target_damaged`,
   `on_target_killed`, `on_owner_dying`, `on_cassie_finished`, `session/dummies.rs::dummy_key_send`,
   `on_workstation_attachment_change`) на `firearm_owner_context_light`, **кроме** тех, что читают
   `near_workstation`/`item_usage_blocked`. Для `on_autosync` добавить lazy `near_workstation`
   (парсить payload sync-id; нужен доступ к `firearms.templates`). Проверить `reflex_sight`,
   `item_inspection`, scp127, Dummy тесты + wire. (`firearm_owner_context_light` уже `pub(crate)`.)
2. **`OwnerContext`**: после подтверждения отсутствия читателей удалить `movement_state` и `conn`
   (+ их заполнение) или документировать; обновить конструкторы в тестах вне `firearms/`.
3. **`Pickups`** (`pickups.rs`): §4D предложение — `inventories.destroy_item_state(serial)` на
   реальных destroy-путях + захват `serial` до `remove_tracked`, **не** на pickup/transfer; либо
   `prune_orphaned_serials`. Проверить `reserve_ammo_entries`, `contains_serial`, `always_update`,
   `next_serial` wrap, wire. `pickups.rs` не трогался.
4. **`sync_reserve_ammo`**: рассмотреть spectator-first + reorder с точным сохранением `reserve_last_sent`
   (и/или обновление `reserve_last_sent` в `send_reserve_ammo_to`) + scratch для `entries`/`spectators`;
   дифференциальный тест spectator join/leave + reserve change order. `ReserveAmmoSync.UpdateDelta`.
5. **`update_owner`**: если profiling покажет — инкрементальный индекс с инвалидацией; сейчас rebuild
   дешевле. Не менять ради сложности.
6. **`scp127`**: `tiered` clone per `equip_update`; `OwnerContext` scp127-поля уже минимизированы.
7. **README/PLAN**: добавить ссылку `docs/round3-p1c-inventory.md`, статус P1c (мой отчёт; интеграция
   отдельно); общие интерфейсы — через интегратора.
8. **Round-3 harness**: `any_online_near`-счётчик и `always_update` processed-count metric для точной
   приёмки «число пространственных запросов / обработанных активных предметов»; `firearm_context`
   уже есть. Замеры не параллелить.
9. **`git stash` A/B / `differential replay`**: подтверждать не только `mirror_bytes`, но и полный
   event-stream ordering diff; `equal counts and bytes` + unit equivalence уже даёт сильный сигнал.

## 11. Не затронутые области

Rapier, SCP-018, моторика, сетевой транспорт, SLForge SDK, LabAPI, EXILED, `pickups.rs`,
`session.rs`, `workstations.rs`, `scp127*` (только чтение; `has_burst` обёртка над `inaccuracy`),
`microhids`/`jailbirds`/`scp1509s`/`marshmallows`, `microhid`/`jailbird`/scp1509 update-пути,
`sync_reserve_ammo`, `process_firearms`, `send_firearm_sync`, `on_autosync*`, `hitreg`, `resources`,
`systems`. `update_with_context`/`always_update_instance`/`push_effects`/`firearm_owner_context`
сигнатуры сохранены; добавлены только `*_into`, `always_update_needed`, `always_update_serials_into`,
`push_effects_iter`, `firearm_owner_context_light`, `has_burst`, `update_effects`.
