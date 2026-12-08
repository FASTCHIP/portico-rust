# Portico Rust

Нативный перенос [Portico](https://github.com/FASTCHIP/portico) на Rust. **Предварительная версия. Git содержит исходники; EXE и RPM собираются в GitHub Actions.** Исходники рабочего Electron-клиента сохранены в истории: тег `v0.1.0-19.ru.preview`, коммит `ca126ee3da1b32e48e8b14905302d60cd2400933`. Лицензия собственного кода — MIT, автор — **fastchip**. У зависимостей свои лицензии.

Portico предназначен для работы человека через настольный интерфейс. MCP-сервера и внешнего API управления для LLM-агентов в продукте нет.

## Настольный Windows preview

`portico.exe` — нативное окно Rust с деревом сохранённых подключений, вкладками, книгой учётных записей, выбором темы и интерфейсом RU/EN. Локальный терминал использует ConPTY. В интерактивном SSH сначала подтверждается ключ сервера, затем выполняется вход с паролем или выбранным ключом. Файловая панель SFTP использует тот же сеанс; новое назначение не перезаписывает существующий файл. Ручной Telnet не получает сохранённый пароль. Windows DPAPI защищает секреты текущего пользователя, а чтение списка профилей и настроек не раскрывает их.

```powershell
# На чистом дереве: оригинальные SSH-крейты в отдельном Cargo source ID.
# Без сети используйте локальный --cargo-home и опустите --download.
python tools/prepare-rdp-deps.py --download
python tools/prepare-rdp-deps.py --check
cargo build --locked --release -p portico-app --bin portico
.\target\release\portico.exe
# Отдельный профиль, без изменений старого Electron-клиента:
.\target\release\portico.exe --profile-dir "$env:LOCALAPPDATA\Portico-Rust-Test\profile"
```

## Desktop preview 2

- Дерево сессий: подпись следует за мышью при переносе, папка назначения подсвечивается, у краёв списка работает автопрокрутка. Имена папок выровнены влево. Для сессий доступны 24 пиктограммы.
- Ширину SFTP можно менять мышью. Поле пароля получает фокус и показывает каретку; у Windows-приложения есть собственная иконка.
- RDP по IP без внутреннего DNS: можно подтвердить несовпадение имени по отпечатку. Замена закреплённого сертификата блокирует вход. Доступен и строгий режим.
- Во встроенном RDP настраиваются разрешение, глубина цвета и эффекты. Параметры устройств и RD Gateway экспортируются в `.rdp` для отдельного клиента Windows, а не перенаправляются во встроенную вкладку.

## В этом снимке

- Отдельные окна SFTP-редактора с подсветкой. Ctrl+S сохраняет на сервер с проверкой конфликтов. Лимит текста — 256 КиБ. Перед записью создаётся **незашифрованная** аварийная копия в приватном профиле.
- Встроенный RDP с проверкой сертификата и базовым NLA/NTLM; доменный Kerberos и перенаправления устройств не подтверждены.
- Раскладки панелей, поиск по терминалу, SSH jump, ручные туннели, SOCKS5 и метрики Linux через SFTP. В чёрно-зелёной теме отметка вкладки сохраняется при переходе фокуса клавишей Tab.
- Linux-хранилище паролей, оконный вход в сессию и перенаправления не подтверждаются сборкой пакета.

## Сборки GitHub Actions

`Native packages` запускается для PR в `main`, при push в `main` и вручную (**Actions → Native packages → Run workflow**). В успешном запуске раздел **Artifacts** содержит `portico-windows-x86_64` (нативный `portico.exe`, лицензии и SHA-256) и `portico-fedora44-x86_64` (RPM и SHA-256). Хранятся 7 дней. В Git попадают только исходники и рецепт; workflow не создаёт Release. Это проверочные сборки, не замена отдельной оконной/аппаратной приёмки.

Windows: MSVC, закреплённый Rust, `cargo build --locked --release --target x86_64-pc-windows-msvc -p portico-app --bin portico` со статическим CRT. npm-модули тестового SSH-сервера устанавливаются по `qa/ssh-peer/package-lock.json` и в EXE не входят. Fedora: исходники текущего коммита, проверенные path-патчи и `cargo vendor --locked`; spec запускает `cargo build --frozen`, затем CI устанавливает именно созданный RPM в **новый** контейнер Fedora 44 и запускает установленную `/usr/bin/portico`.

## Проверка на Windows

Для сборки нужны Git, Python 3 и Rust MSVC с Windows SDK. Для SSH-тестов дополнительно нужен Node.js с модулями одноразового сервера (клиент их не использует). В отдельной копии исходников:

```powershell
python tools/prepare-rdp-deps.py --download
python tools/prepare-rdp-deps.py --check
npm ci --prefix qa/ssh-peer --no-audit --no-fund
npm test --prefix qa/ssh-peer
$env:PORTICO_QA_NODE = (Get-Command node.exe).Source
$env:PORTICO_QA_SSH2 = (Resolve-Path qa/ssh-peer/node_modules/ssh2).Path
$env:PORTICO_QA_NODE_PTY = (Resolve-Path qa/ssh-peer/node_modules/node-pty).Path
cargo test --locked --workspace
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Скрипт подготовки проверяет архивы зависимостей по SHA-256 и применяет опубликованный патч eframe для доступности отдельных окон. Проверки окон и FreeRDP требуют отдельного стенда; не использовать рабочие сеансы и личные ключи. Идентификатор приложения остаётся `preview-r5`; эта публикация исходников содержит последующие изменения и не является новым бинарным выпуском r5. Лицензия и происхождение шрифта Cantarell указаны в `crates/portico-desktop/assets/fonts/`.
