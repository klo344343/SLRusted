# Раунд 1.5, агент 05: корректность оптимизаций `sl-physics`

> Статус: **проверено локально, найден и исправлен баг консервативности swept-bounds**.
> Ветка: `opt/round15-05-physics`, база `4c86cfe49e404c36749c2d40037a5a2f30a1f383`.
> push/merge/rebase не выполнялись, клиент не запускался.

## 1. Что проверялось

Оптимизации из `337cfc3` (`body_bounds`, triangle AABB-prefilter, `Aabb::ray_padded`,
`Bvh::ray_padded`) и early-exit из `57e53eb`. Задача — доказать, что query-путь даёт те же
результаты, что и до оптимизаций, на граничных геометриях и при всех путях инвалидации.

Не менялись: solver Rapier, timestep, seNetwork/протокол, `Session`, главный цикл, игровая
геометрия и caller-код в `sl-game` (кроме исправления подписи бенчмарка, см. §5).

## 2. Метод: test-only differential-орáкул

В `crates/sl-physics/src/differential.rs` добавлен `Reference` — не полный клон движка, а
тестовая реализация **дооптимизационного query-пути**:

- статическая часть — обход TLAS/BVH как и в текущем коде;
- динамическая часть — линейный проход по **всем** `dynamic`-инстансам, без `body_bounds`;
- перед точным `ray_triangle`/`sphere_triangle` нет per-triangle AABB-prefilter;
- поиск hit'ов идёт без early-exit поFiltered-множеству.

Точная математика пересечений (`ray_triangle`, `sphere_triangle`, `ray_primitive`,
`ray_padded`) переиспользуется из `sl-physics`. Поэтому расхождение между `Reference` и
текущим путём указывает именно на broad phase / traversal order / prefilter, а не на
primitive-функции. Источник сравнения: `git diff 337cfc3^ 337cfc3 -- crates/sl-physics/src/{lib.rs,math.rs,bvh.rs}`.

Сравнение:idempotent по фиксированным seed (`fixture(seed)`), дополнительно используются
генеративные сценарии с детерминированным PRNG.

## 3. Покрытые случаи

| Категория | Что проверено |
|---|---|
| Пути запросов | `Raycast`, `RaycastAll`, `Linecast`, `SphereCast`, `SphereCastAll`, `CheckSphere`, `OverlapSphere` |
| Геометрия | mesh + box + sphere, тонкие треугольники, касание грани и ребра, equal-distance hit'ы |
| Числа | radius `0.049`, нулевые и отрицательные компоненты направления, numerical boundaries |
| Трансформы | non-uniform scale, повёрнутые коллайдеры, вращающаяся панель между сэмплами |
| Динамика | `set_body_pose`, `set_body_transform`, `set_group_progress`, `remove_body`/re-add, group flags |
| Порядок | порядок hit'ов и первый hit в `sphere_cast`, early-exit callback |
| Слои | layer mask, trigger filtering, `active()` — вызовы остались на прежних местах |

Все сравнения `Reference` ↔ текущий путь проходят без расхождений. Тесты:
`fixed_seeds_match_pre_optimization_queries`, `dynamic_updates_and_removal_match_pre_optimization_queries`,
`callback_early_exit_and_equal_distance_order_match`, `thin_triangle_grazing_queries_match_reference`,
`rotating_panel_query_finds_the_between_samples_pose`.

Инвалидации `body_bounds` в `lib.rs`: `rebuild_dynamic`, `set_body_pose`,
`set_body_transform`, body-ветка `set_group_progress`; `remove_body` проходит через
`rebuild_dynamic`. Все эти пути задействованы в differential-тестах.

## 4. Найденный баг: swept AABB вращающейся панели

**Red-тест:** `rotating_panel_swept_bounds_stay_conservative`.
Сценарий: box `3.0 × 0.1 × 0.1`, rotation `π/2` вокруг origin, 8 сэмплов на интервале
progress `0..=1`. На `progress = 0.005` фактический AABB имеет `min x = -1.5003464`,
тогда как union сэмплированных AABB давал `min x = -1.5`. То есть между сэмплами геометрия
выходила за границы broad-phase box, что могло привести к пропущенному hit'у (дверь/люк в
промежуточной позе).

Причина: поворот даёт нелинейную зависимость AABB от progress; union 8 сэмплов не является
консервативной оценкой дуги.

**Fix** в `crates/sl-physics/src/lib.rs`: добавлена `panel_sweep_margin(motions, bounds, samples)`;
`make_instance()` теперь берёт union `bounds.transformed(motion).padded([margin; 3])`.

Обоснование оценки: все motion в `panel_motion_affine` — rigid; для slerp угловая скорость
постоянна, поэтому перемещение любой точки коллайдера между соседними сэмплами ≤
`speed / samples + 1e-4`, где `speed` суммирует `|delta| + angle * reach` по всем motion,
а `reach` учитывает радиус collider и pivot. Для чистых sliding-панелей margin равен нулю:
AABB параллельно перенесённого box линейно зависит от progress, и сэмплы уже покрывают sweep.

Дополнительные тесты: `randomized_rotating_panel_sweeps_are_conservative` и
`rotating_panel_query_finds_the_between_samples_pose` (последний проверяет, что запрос
действительно видит панель в позе между сэмплами). До фикса оба red-теста падали.

## 5. Исправление physics benchmark

В `crates/sl-game/examples/physics_bench.rs` подпись `chamber state hash` соответствовала
hash только pickup'а (`BODY`), а не кабины лифта. Теперь:

- `state_fingerprint(sim, ids, extra)` хеширует и `extra` — кинематические motion;
- `measure_chamber()` включает `Dynamics::chamber_motion(CHAMBER)` и печатает
  `chamber+item state hash`;
- в doc-комментарии прямо сказано, что fingerprint — smoke signal, а не доказательство
  полной bitwise/physical эквивалентности: не покрываются остальные тела, статическая
  иерархия и промежуточные шаги, возможна коллизия hash.

Старые числа из `docs/night-optimization/integration/physics-comparison.md` остаются
историческими замерами с оговоркой про неверную подпись:

| Сценарий | mean до → после | p95 до → после |
|---|---:|---:|
| Без дверей, 100 sweeps | 537.29 → 354.56 µs | 622.1 → 411.2 µs |
| С анимированными дверями, 100 sweeps | 746.10 → 555.18 µs | 891.4 → 683.6 µs |

**Новые изолированные замеры после swept-bounds фикса не проводились**: в этом worktree
нет локального `data/` (только read-only `D:\SLRusted-new-main\data`), поэтому comparative
bench с реальной геометрией не запускался. Прирост в таблице относится к оптимизациям
`337cfc3`, а не к этому фиксу; фикс добавляет консервативный margin и может незначительно
увеличить число кандидатов у вращающихся панелей.

## 6. Сценарий клиентской QA (выполняет владелец)

1. **Двери:** пройти/прыгнуть через вращающиеся створки в момент открытия и закрытия;
   кинуть гранату/флешку так, чтобы sweep проходил через зазор; проверить отсутствие
   «фантомных» попаданий и пропусков по сравнению с официальным сервером.
2. **Лифты:** поехать в кабине, выбросить предмет, стрелять через кабину на разных высотах;
   проверить, что кабина и pickup не «проскакивают» и hit'ы registration соответствуют.
3. **OH-58D / вертолёт:** пролёт вплотную к геометрии и стрельба вблизи стен;
   проверить отсутствие внезапных hit'ов по невидимым collider'ам.
4. **Хитбоксы:** стрельба по рукам/ногам/голове на границах, в положении лёжа и приседа;
   проверить совпадение урона и попаданий.
5. **Слои и триггеры:** граната vs стена/стекло, проход через trigger-зоны без срабатывания
   как solid; проверить, что query trigger filtering не изменился.
6. **Нагрузка:** 20 игроков, анимированные двери, серия из ~100 гранат; сравнить время тика
   с официальным сервером на той же карте.

Клиент в рамках этой работы не запускался; все выводы основаны на in-process тестах.

## 7. Команды и результат

```sh
cargo fmt --all
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p sl-physics --lib          # 43 passed
cargo test --workspace                  # все suite зелёные
```

Команды запускались через `tools/run-locked.ps1` с `-TargetDirectory
C:\Users\Finor\AppData\Local\Temp\slrusted-05-physics-target`. `cargo clean` не вызывался.

## 8. Ограничения и что не сделано

- Нет изолированных замеров после swept-bounds фикса (нет локального `data/`).
- Реальный клиентский smoke-test не выполнялся — только in-process тесты.
- Обновление `README.md`/`PLAN.md` не требуется: публичное поведение и roadmap не менялись,
  исправлен только внутренний broad-phase и подпись бенчмарка.
- Отдельный hitreg-бенчмарк и per-query счётчики (dynamic bodies visited, sphere_triangle
  calls) не добавлялись.
-_master key и production-артефакты из `data/` в коммиты не попали.

## 9. Git

Локальные коммиты созданы в порядке: (1) `sl-physics` oracle + sweep fix + тесты,
(2) исправление `physics_bench.rs`, (3) этот отчёт. push/merge/rebase не выполнялись.
Итоговый `HEAD` и чистое дерево проверены в конце работы.
