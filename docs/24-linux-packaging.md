# Пакеты Linux

## AppImage

Сначала собрать `target/release/GrazySAI`, затем передать путь к официальному
`appimagetool` в `APPIMAGETOOL`:

```bash
cargo build --release -p paint-app --bin GrazySAI
APPIMAGETOOL=/path/to/appimagetool tools/build-appimage.sh 1.4.8 /path/to/output
```

Скрипт собирает AppDir и AppImage с бинарником, ярлыком, значком, метаданными и лицензией.
Графические драйверы и базовые системные библиотеки в пакет не копируются. Содержимое
AppImage доступно только для чтения, поэтому встроенная установка обновления скрыта;
страница выпуска остаётся доступной. Для проверки на системе без FUSE можно запустить
`GrazySAI-….AppImage --appimage-extract-and-run --self-test отчет.txt`.

Исходник значка — `assets/grazysai.svg`; PNG 256×256 для пакета и 64×64 для окна.
Оконный PNG сделан меньшим: X11 не принял значок 256×256 как `_NET_WM_ICON` на местном Xvfb,
а 64×64 принял.

Проверочный пакет, собранный на Debian 13, требует `GLIBC_2.39` (по `readelf --version-info`).
Перед выпуском для широкого круга дистрибутивов бинарник следует собирать в более старом
Linux-окружении и проверять на целевых системах. Это ограничение текущего локального пакета.

## Flatpak

Локальный манифест — `io.github.grazyping.GrazySAI.json`. Он собирает приложение в
`org.freedesktop.Sdk//26.08` с расширением `rust-stable`. Список офлайн-источников Cargo
`flatpak/cargo-sources.json` создаётся официальным `flatpak-cargo-generator.py` из `Cargo.lock`:

```bash
python3 /path/to/flatpak-builder-tools/cargo/flatpak-cargo-generator.py Cargo.lock \
  -o flatpak/cargo-sources.json
flatpak-builder --user --install-deps-from=flathub --force-clean \
  --repo=/path/to/local-repo /path/to/local-build io.github.grazyping.GrazySAI.json
flatpak build-bundle /path/to/local-repo /path/to/GrazySAI.flatpak io.github.grazyping.GrazySAI
```

При запуске манифест даёт X11 для XInput 2, доступ к видеокарте, домашней папке с рисунками и
сети для проверки обновлений. Эти разрешения и работа планшета требуют проверки в установленном
пакете, особенно в Steam Deck Desktop Mode. Программа использует XWayland для нажима пера;
`fallback-x11` вместо постоянного X11 здесь не подходит.

Манифест прошёл `flatpak-builder --show-manifest` (880 записей источников), а метаданные прошли
`appstreamcli validate --no-net`. Локально программа собралась в SDK 26.08, экспортировалась в
репозиторий и упакована в `.flatpak`; пакет установился для пользователя. `flatpak run --user
io.github.grazyping.GrazySAI --self-test` прошёл, главное окно открылось на скрытом X11-экране
через OpenGL. Проверка GPU-пути, реального планшета и скорости на Steam Deck остаётся.

На рабочей машине Flatpak и SDK были установлены только в пользовательский каталог или временно
распакованы. Временно распакованным инструментам недоступны системные помощники для извлечения
отладочной информации и AppStream Compose, поэтому в локальном манифесте отключены оба этапа;
исходный `metainfo.xml` остаётся в пакете и проходит проверку. Для выпуска на Flathub или в
другом репозитории эти этапы нужно вернуть и проверить в обычной установке `flatpak-builder`.
Также следует заменить локальный источник `type: dir` на зафиксированный тег и commit удалённого
репозитория и повторить проверки на целевых системах.
