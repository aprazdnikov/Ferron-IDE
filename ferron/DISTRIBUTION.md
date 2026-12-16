# F7 · Выпуск Ferron

[Установка](RELEASE.md) · [Обновление ядра](UPSTREAM.md)

Как в agent-hub, источник пакетов фиксирован, а способ установки зависит от формата. Как в Orca, метаданные отделены от файлов конкретной версии. Первый канал — GitHub Releases. Свой сервер, DNS и токен пользователя не нужны. При необходимости добавьте зеркало на downloads под существующим доменом с TLS для этого имени. Сохраняйте подписанные байты без изменений и старые ссылки для уже установленных клиентов.

## Подготовка

1. Увеличьте версию в ferron/release/VERSION. Первые три числа соответствуют Zed, последнее — ревизия Ferron с единицы. Проверьте локальные изменения по UPSTREAM.md.
2. Запустите Ferron release candidates вручную на main, при изменениях ferron/release в main или ferron/f7-release либо для тега v<версия>. Workflow только читает репозиторий. Проверьте логи Ubuntu, Windows, macOS Intel и Apple Silicon. Для локальной сборки Linux следуйте RELEASE.md.
3. Для публичного выпуска подготовьте нативные подписанные пакеты из той же ревизии. На Windows задайте RELEASE_VERSION и FERRON_SIGN_THUMBPRINT для windows.ps1 с signtool в PATH. На Mac задайте APPLE_APPLICATION_IDENTITY, APPLE_INSTALLER_IDENTITY и APPLE_NOTARY_PROFILE для macos.py с Developer ID Application, Developer ID Installer и профилем notarytool. Повторите шаги сборки workflow на доверенных машинах. Проверьте подписи через Get-AuthenticodeSignature и pkgutil --check-signature, результат нотариализации и установку на чистой системе. Без этих настроек CI создаёт тестовые пакеты. publish.py не проверяет идентичность издателя ОС.
4. Соберите в candidate/ файлы из четырёх сборок, включая исходники Linux. Проверьте происхождение и соответствие тегу до подписи. Используйте OpenSSL 3 на доверенной машине.

```sh
python3 ferron/release/publish.py sign candidate
python3 ferron/release/publish.py verify candidate
# Только после согласования и отправки тега
python3 ferron/release/publish.py draft candidate
```

Для локальной проверки только Linux добавьте --linux-only к sign и verify. Черновик требует все платформы. Проверьте вложения и описание вручную перед публикацией стабильного выпуска как Latest. Выполните --check-update с предыдущей версии. До первой публикации ожидается ошибка загрузки.

## Проверка доверия

Закрытый ключ Ed25519 хранится вне проекта в ~/.local/share/ferron-release/updates-ed25519.pem с правами 0600. Создайте защищённую резервную копию офлайн. Для плановой ротации сначала распространите подписанный старым ключом клиент с новым открытым ключом. При утрате ключа потребуется доверенная переустановка.

Для первой установки получите ferron/release/updater/public.der независимо из проверенной ревизии. В каталоге скачанных файлов проверьте подпись и сравните размер и SHA-256 выбранного установщика с записью files в JSON.

```sh
openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey public.der -in ferron-update.json -sigfile ferron-update.sig
```

Клиент проверяет подпись до разбора JSON, выбирает более новую версию, строит имя файла по ОС и типу установки и сверяет размер и SHA-256. При ошибке повторите проверку позже. Для отката вручную установите проверенный предыдущий пакет. Клиент не выполняет фоновых установок.

## Проверка обновления без публикации

После локальной подписи Linux запустите в корне проекта следующие команды. В тесте используется клиент с предыдущим номером версии, поскольку F6 ещё не содержал обновлятор. Подменяется только загрузка через curl. Тест проверяет адреса, подпись, отказ при изменении манифеста и архива, а также совпадение сохранённых байтов.

```sh
RELEASE_VERSION=1.32.0-2 cargo build --locked --manifest-path ferron/release/updater/Cargo.toml --target-dir target/update-test
python3 ferron/release/test_update.py candidate target/update-test/debug/ferron-update
```
