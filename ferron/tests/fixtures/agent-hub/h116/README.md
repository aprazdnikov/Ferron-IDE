# IPC 1.9 · H11.6

Каждый request и response в schemas.json является самостоятельной схемой.
Примеры в examples.jsonl идут парами. Первая пара показывает план второго мнения,
вторая подтверждает его однократный запуск, третья и четвёртая возвращают
результаты мнения и Workspace. Пятая показывает отказ устаревшей редакции,
шестая — ответ прежнего владельца без расширений. Отсутствие результата
не означает успех. Для Workspace проверьте отдельное согласие review,
задачу, последнюю завершённую попытку и исходный UUID.

При context.effective примените одноимённую схему к context.access.effective
или execution.effective. Перед подтверждением вызовите
hub_protocol::effective::matches_plan на исходном JSON результата.
Для isolated дополнительно требуются локальный владелец, возможность
context.isolated.source_readonly и соответствующая схема для context.access.
Создание карточки по шаблону не заменяет tasks.preview. Старые клиенты
могут отвергнуть автономный план. Не повторяйте запуск в другом режиме.
Схемы v1 и g06 остаются прежними. В followup.v1 поле effective исключено
из старого хеша. Владелец отдельно сверяет полную политику по билету.

Повтор из корня SDK

    cargo run --locked --offline -p hub-protocol --example h116 | diff - protocol/ferron/h116/schemas.json
    cargo test --locked --offline -p hub-protocol --test h116

## Команды

При context.effective проверяйте результат teams.list и teams.plan через
effective::matches_team_roster, а teams.preview через effective::matches_team_plan.
У каждой доступной роли teams[].roles[].effective соответствует схеме
context.effective. Сравнивайте роль по имени внутри группы. У Pi approval
независим от thinking. Недоступные роли не содержат effective.
Старые владельцы могут не передавать teams в плане или effective в роли.

Политика роли описывает настройки CLI. Она сама по себе не разрешает запуск.
H11.6 возвращает team_isolation_unavailable, поскольку команды требуют
изолированного дерева, а его защита для нескольких ролей не подтверждена.
Новые preview, start, resume и handoff команд недоступны. Сохраняются
чтение состава и плана, остановка действующей задачи и поиск прежней квитанции.
