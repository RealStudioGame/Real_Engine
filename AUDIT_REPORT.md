# Real Engine — проверка архива

Дата проверки: 2026-12-07  
Основа проверки: приложенный `Real_Engine-main.zip`.

## Исправлено в этой копии

1. **README был устаревшим и вводил в заблуждение.** Он заявлял о Jolt Physics, но в исходниках и Cargo-манифестах архива интеграция Jolt не обнаружена. Описание заменено на возможности, которые видны в текущей структуре кода.
2. **Метаданные лицензии не совпадали.** Файл `LICENSE` содержит GNU GPL v3, в то время как все пять Cargo-манифестов объявляли `MIT`. Поле `license` приведено к `GPL-3.0-only`.
3. **Сборочный скрипт поздно обнаруживал отсутствие тестовых карт.** До этого он пытался запускать тесты, которым нужны файлы из `maps/`. Добавлена ранняя проверка `maps/test_lab.map`, `maps/test_lab_vmf.vmf` и `maps/test_hall.map` с понятной ошибкой и подсказкой про `-SkipTests`.
4. **Комментарии Cargo описывали ограничение слишком категорично.** Cargo документирует `dylib` как допустимый тип библиотечной цели ([Cargo Targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html#the-crate-type-field)). Комментарии обновлены: раздельные workspace/сборки описаны как выбранная схема изоляции проекта, а не как абсолютный запрет Cargo.

## Найденная проблема архива, которую нельзя честно исправить без исходных ресурсов

В ZIP отсутствует каталог `maps/` и все файлы карт. При этом:

- `crates/launcher/tests/maps.rs` требует `maps/test_lab.map` и `maps/test_lab_vmf.vmf`;
- тесты в `src/physics/mapfile.rs` и `crates/launcher/src/client_link.rs` требуют `maps/test_hall.map`;
- `build.ps1` создаёт ссылку на корневой `maps/` для тестов launcher.

Я не генерировал поддельные карты вместо отсутствующего контента: такие файлы могли бы скрыть потерю настоящих ресурсов и не соответствовать ожиданиям тестов. Для полного тестового прогона восстановите оригинальную папку `maps/` из репозитория/резервной копии. До этого `-SkipTests` позволяет пропустить тестовый этап, если сама сборка проходит.

## Что не удалось проверить

В среде проверки отсутствуют `rustc`, `cargo` и PowerShell. Поэтому здесь не выполнялись `cargo check`, `cargo build`, `cargo test` и фактический запуск `build.ps1`. Следовательно, это статическая проверка архива, а не подтверждение успешной компиляции или отсутствия всех runtime-багов.

После восстановления `maps/` проверьте на Windows x64 с MSVC:

```powershell
.\build.ps1 -Release
```

Если сначала нужно проверить только компиляцию:

```powershell
.\build.ps1 -Release -SkipTests
```

## Изменённые файлы

- `README.md`
- `AUDIT_REPORT.md` (новый)
- `Cargo.toml`
- `crates/client/Cargo.toml`
- `crates/server/Cargo.toml`
- `crates/launcher/Cargo.toml`
- `engine-test/Cargo.toml`
- `build.ps1`

## Дополнительный аудит: ResizeBuffers и полноэкранный режим

Основание: исходники архива и предоставленный пользователем лог запуска/сборки. В пользовательском логе подтверждены успешные сборки всех четырёх проектов и успешное выполнение 1009 тестов; runtime-сбой происходит уже после загрузки модулей, на изменении размеров swap chain.

### Исправлено в патче

1. **Критический runtime-баг: `ResizeBuffers` получал `DXGI_ERROR_INVALID_CALL` (`0x887A0001`).** `RenderDevice` держал прямую COM-ссылку на back buffer в `back_buffer`, а immediate context мог продолжать держать его RTV привязанным. Старый код вызывал `Flush` до освобождения ссылок, сбрасывал `rtv`, но не сбрасывал `back_buffer` и не отвязывал render target. Теперь перед `ResizeBuffers` вызывается `OMSetRenderTargets(None, None)`, освобождаются `rtv`, `back_buffer` и depth-объекты, после чего выполняется `Flush`. Это соответствует требованию DXGI отпустить все прямые и косвенные ссылки на back buffer перед изменением размеров.
2. **F11/Alt+Enter повторно переключали режим при удержании клавиши.** `WM_KEYDOWN` создаёт повторные сообщения с установленным bit 30 в `lParam`; старый обработчик реагировал на каждое. Теперь fullscreen toggle обрабатывается только на первом сообщении физического нажатия. Добавлены два unit-теста для распознавания auto-repeat.
3. **После F11 оставались старые размеры интерфейса.** Renderer получал новый размер, но локальные `width` и `height`, используемые HUD/overlay, не обновлялись в ветке `toggle_fullscreen`. Теперь они обновляются сразу после успешного resize.
4. **Проверка `quit` могла незаметно сбрасывать отложенные события окна.** В начале цикла использовался `take_events()`, который очищал весь пакет событий, хотя там проверялся только `quit`. Это могло поглотить `resized`, выставленный синхронным `SetWindowPos`. Теперь ранняя проверка читает `events()` без очистки; обработка и очистка остаются в штатной точке цикла.
5. **DXGI мог самостоятельно обрабатывать Alt+Enter параллельно с собственным borderless-обработчиком движка.** После создания swap chain теперь на связанной DXGI factory устанавливается `DXGI_MWA_NO_WINDOW_CHANGES`, чтобы DXGI не переключал окно в exclusive fullscreen поверх собственного Win32-переключения движка.

### Что ещё заметил, но не менял в этом патче

- `Window::new` передаёт `width` и `height` в `CreateWindowExW` как размеры внешнего окна, хотя комментарий обещает размер клиентской области. Поэтому заданное через `-width`/`-height` разрешение окна может отличаться от фактического внутреннего разрешения на величину рамки и заголовка. Это отдельное UX-исправление; оно не является причиной `0x887A0001`.
- Фактическое поведение Direct3D нельзя подтвердить без запуска на Windows и повторения изменения размера/переключения fullscreen. В этой среде нет Windows/D3D11 runtime и Rust toolchain, поэтому этот патч не объявляется скомпилированным или runtime-проверенным здесь.

### Проверка на Windows

Из корня проекта:

```powershell
cargo test --release
.\build.ps1 -Release
```

Затем запустить `dist\real_engine_launcher.exe`, проверить F11 и Alt+Enter, возврат в оконный режим, изменение размера перетаскиванием рамки и сворачивание/восстановление окна.

Документация Microsoft:
- [IDXGISwapChain::ResizeBuffers — требуется освободить все прямые и косвенные ссылки на back buffers](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-resizebuffers)
- [IDXGIFactory::MakeWindowAssociation — управление обработкой Alt+Enter и изменениями окна со стороны DXGI](https://learn.microsoft.com/en-us/windows/win32/api/dxgi/nf-dxgi-idxgifactory-makewindowassociation)

## Файлы нового патча

- `src/render/renderer.rs`
- `src/platform/window.rs`
- `crates/launcher/src/main.rs`
- `src/physics/mapfile.rs` (сохранён ранее исправленный тест выбора VMF/BSP)


## Дополнительный аудит: VMF/VMT/VTF и missing-texture

### Исправлено в этой копии

1. **Отсутствующая текстура не имела однозначного визуального fallback.** Добавлено назначение `MaterialMaps::missing()` при отсутствии VMT/VTF или неподдерживаемом/повреждённом файле. Checkerboard состоит из красных и чёрных texel-ов и строится из Rust-кода; внешняя PNG/BMP не требуется. Имя не загрузившегося материала выводится в лог.
2. **VMF терял исходное имя материала.** Парсер сохраняет имя внешнего Source-материала и прокидывает его до texture loader. Перед этим built-in palette slots, которые реально заняты brush-ами текущей карты, резервируются, чтобы custom материал не перезаписывал concrete/brick и т.п.
3. **VMT `patch/include` неправильно обрабатывал include с `.vmt`.** Поиск больше не добавляет `.vmt` повторно; понимает `materials/...` и путь от `materials/` root. `insert`/`replace` накладываются на включённый базовый материал.
4. **VTF 7.3+ мог неверно читать ресурсные данные.** Добавлен поиск resource entry высокодетального изображения и абсолютного offset. Для VTF 7.0–7.2 учитывается low-res preview. Размер меньших mip-уровней вычисляется с учётом количества кадров, cube faces и depth slices.
5. **Исправлены/добавлены регрессионные тесты** для checkerboard, VMT→VTF загрузки, VMT patch include, VTF resource offset, mip offset и распространённых цветовых форматов.

### Поддерживаемые возможности

- VMF: Hammer KeyValues blocks, brush plane data, entity keys/connections/origin, извлечение имен материалов; внешний материал попадает в один из 18 renderer slots.
- VMT: `$basetexture`, `patch/include`, `insert` и `replace` для простых значений.
- VTF: версии 7.0–7.5; DXT1/DXT1 one-bit alpha/DXT3/DXT5, RGBA/ABGR/ARGB/BGRA/BGRX, RGB/BGR, blue-screen RGB/BGR, RGB565/BGR565, I8, IA88, A8.

### Известные ограничения, которые остаются

- VMF brush представляется AABB, поэтому наклонные и сложные геометрические формы теряют исходную форму.
- Для одного VMF brush применяется один материал (первый найденный side); отдельные стороны brush не получают отдельные material IDs, UV axes Hammer не используются.
- `patchDef`, displacement-сетки и models/static props не рендерятся как в Source.
- VTF декодер берёт первый кадр, первую cube face и первый Z-срез. P8 и редкие форматы пока отказываются с ошибкой.
- VTF alpha читается, но текущий world shader использует только RGB; alpha-test и прозрачное смешивание для Source brush materials не реализованы.
- Source shader features (`$bumpmap`, `$envmap`, proxies и другие параметры), baked lightmaps и полноценная gamma/material pipeline Source не реализованы.
- Доступно 18 material slots. При переполнении часть уникальных материалов будет отображаться с общим/fallback слотом.

### Проверка

В окружении создания ZIP нет `cargo`, `rustc`, `rustfmt`, PowerShell или Windows/D3D11 runtime. Следовательно, изменения статически просмотрены и снабжены regression tests в исходниках, но не скомпилированы/не запущены здесь. Пользовательский предыдущий log подтверждает 1009/1009 тестов для состояния до настоящего VMF/VTF hotfix; новый ZIP надо проверить на Windows командой:

```powershell
cargo test --release
.\build.ps1 -Release
```

Не считать предыдущий зелёный прогон подтверждением новых изменений.
