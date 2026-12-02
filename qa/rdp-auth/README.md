# RDP: изолированное доказательство CredSSP, кадра и ввода (Windows x64)

**Это headless QA, не функция Desktop и не отдельная поставка клиента.**
`portico-rdp-auth-proof` на Rust/IronRDP компилирует тот же исходник TLS gate из
`crates/portico-rdp`. Нужен отдельный `Cargo.lock`: в общем workspace у
`ironrdp-connector 0.12.0` → `picky 7.0.0-rc.26` требуется `pkcs1 =0.8.0-rc.4`,
несовместимый с `pkcs1 ^0.8` у `russh 0.65.4`. Основной workspace сохраняет
свои SSH/RSA и TLS-зависимости; его `portico-rdp` пока предоставляет только
negotiation/TLS. Публичный TLS API не изменён.

## Что именно проверяется

- Клиент сверяет точный DER leaf и проверяет TLS штатным gate, затем берёт
  открытый ключ из сертификата реально установленного TLS и продолжает
  CredSSP на том же сокете. Пароль поступает по одноразовому stdin только
  после маркера верификации; в последующем Client Info пароль не передаётся.
  Нет редиректов, fallback, системного SSPI или подключения к KDC.
- `windows_proof.py` компилирует **только тестовый сервер** из существующего
  `qa/fixture/wheel-peer.c`. Он слушает `127.0.0.1`, принимает только NLA,
  настраивает пакет `ntlm` и одноразовый WinPR `qa.sam`, запускается с
  `WINPR_NATIVE_SSPI=0` и `WLOG_LEVEL=OFF`. Нет учёток Windows, изменений LSA
  или системного trust. Данные и ключи временные, пароли и NT-хеш не выводятся.
- На одном listener проходят четыре отдельных TCP-соединения: `A/A` и `B/B`
  с правильным ответом, один отрицательный контроль с неверным паролем, и
  `B/A` после перевыпуска leaf с тем же RSA-ключом. Для `B/A` harness не
  посылает пароль и требует ноль вызовов password source. Клиентские pins
  и остальная домашняя директория остаются неизменными во всех случаях.
- NLA засчитывается только при независимом `QA_LOGIN 1` от FreeRDP. Далее
  проверяются ещё два факта: RGB в двух точках декодированного буфера
  1024×768 меняется и возвращается; серверные callbacks получили нажатие и
  отпускание клавиши, перемещение и оба направления колеса. Первые пиксели
  были `995533 → 985533 → 995533`.
- На стенде подтверждён `HYBRID` (CredSSP/NTLM); `HYBRID_EX` не проверен с
  реальным peer. Kerberos/KDC и домен не проверены и не разрешены в стенде.
  Не проверялись аппаратные токены/смарт-карты, GPU, физические устройства
  ввода и вывод GUI. FreeRDP не входит в зависимости клиента.

## Воспроизведение

Из корня репозитория в PowerShell. Нужны совпадающие SDK, MinGW GCC,
полный `win32-x64` runtime из существующего TLS smoke и выделенный каталог
под результаты. Перед запуском задайте пути к своим тестовым инструментам в переменных окружения.

```powershell
$sdk = $env:PORTICO_QA_FREERDP_SDK
$gcc = $env:PORTICO_QA_GCC
$runtime = $env:PORTICO_QA_FREERDP_RUNTIME
$out = 'artifacts/full-port/rdp-integration'
$manifest = 'qa/rdp-auth/Cargo.toml'
New-Item -ItemType Directory -Force $out | Out-Null
cargo build --locked --manifest-path $manifest --target-dir "$out/target"
if ($LASTEXITCODE -ne 0) { throw 'QA client build failed' }
python qa/rdp-auth/windows_proof.py --client "$out/target/debug/portico-rdp-auth-proof.exe" --sdk $sdk --gcc $gcc --runtime $runtime --work $out --output "$out/windows-proof.json"
if ($LASTEXITCODE -ne 0) { throw 'RDP proof failed' }
```

Проверки общего workspace: `fmt -p portico-rdp -- --check`,
`test --locked -p portico-rdp`, `clippy --locked -p portico-rdp --all-targets -- -D warnings`,
`check --locked --workspace`. Для отдельного QA workspace укажите
`--manifest-path qa/rdp-auth/Cargo.toml` для fmt, test и clippy; test/clippy
запускались с `--locked` и целевым каталогом из примера.
