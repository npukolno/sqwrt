//! Permission rules and the sandbox: `/permissions`, the approval dialog's choices.

pub(super) const T: &[(&str, &str)] = &[
    // Why a call is asked about, from sqwrt-core's rules (looked up with `tr`).
    ("matches the ask rule {}", "подходит под правило ask {}"),
    // "Always" on an approval saves rules for the project.
    ("always allowed: {}", "теперь всегда разрешено: {}"),
    ("always allowed in {}: {}", "теперь всегда разрешено в {}: {}"),
    ("Always allow {}", "Всегда разрешать {}"),
    ("could not save the rules: {}", "не удалось сохранить правила: {}"),
    // The approval panel's choices and keys.
    ("Always: {}", "Всегда: {}"),
    ("This session", "Только в этой сессии"),
    ("this session only", "только в этой сессии"),
    ("edit the rules", "изменить правила"),
    ("save", "сохранить"),
    ("always:", "всегда:"),
    ("allowed for this session: {}", "разрешено в этой сессии: {}"),
    ("write a rule, such as bash(npm test *)", "нужно правило, например bash(npm test *)"),
    // Line mode's question.
    ("[y]es", "[y] да"),
    ("[a]lways: {}", "[a] всегда: {}"),
    ("[s]ession", "[s] только в этой сессии"),
    ("[N]o", "[N] нет"),
    // What is wrong with a rule (sqwrt-core's rules), alone and as a broken
    // settings.json names it at the start: `{file}: permissions.deny: `rule`: why`.
    ("`{}`: the pattern must end with `)`", "`{}`: шаблон должен заканчиваться на `)`"),
    ("`{}`: it names no tool", "`{}`: не указан инструмент"),
    ("`{}`: a tool's name is letters, digits, `_`, `-`, `.` and `*`", "`{}`: имя инструмента — буквы, цифры, `_`, `-`, `.` и `*`"),
    ("`{}`: the brackets are empty; leave them out to match every call", "`{}`: скобки пусты; без скобок правило подходит под любой вызов"),
    ("`{}`: a pattern in brackets needs one tool, not a `*` in its name", "`{}`: шаблону в скобках нужен один инструмент, без `*` в имени"),
    ("`{}`: `domain:` takes a host, such as `domain:docs.rs`", "`{}`: после `domain:` нужен хост, например `domain:docs.rs`"),
    ("`{}`: web_fetch takes `domain:host` or a URL, such as `https://docs.rs/*`", "`{}`: web_fetch принимает `domain:хост` или URL, например `https://docs.rs/*`"),
    ("`{}`: only bash, edit, write_file, read_file and web_fetch take a pattern in brackets", "`{}`: шаблон в скобках бывает только у bash, edit, write_file, read_file и web_fetch"),
    ("`{}`: there is no home folder for `~`", "`{}`: нет домашней папки для `~`"),
    ("{}: `{}`: the pattern must end with `)`", "{}: `{}`: шаблон должен заканчиваться на `)`"),
    ("{}: `{}`: it names no tool", "{}: `{}`: не указан инструмент"),
    ("{}: `{}`: a tool's name is letters, digits, `_`, `-`, `.` and `*`", "{}: `{}`: имя инструмента — буквы, цифры, `_`, `-`, `.` и `*`"),
    ("{}: `{}`: the brackets are empty; leave them out to match every call", "{}: `{}`: скобки пусты; без скобок правило подходит под любой вызов"),
    ("{}: `{}`: a pattern in brackets needs one tool, not a `*` in its name", "{}: `{}`: шаблону в скобках нужен один инструмент, без `*` в имени"),
    ("{}: `{}`: `domain:` takes a host, such as `domain:docs.rs`", "{}: `{}`: после `domain:` нужен хост, например `domain:docs.rs`"),
    ("{}: `{}`: web_fetch takes `domain:host` or a URL, such as `https://docs.rs/*`", "{}: `{}`: web_fetch принимает `domain:хост` или URL, например `https://docs.rs/*`"),
    ("{}: `{}`: only bash, edit, write_file, read_file and web_fetch take a pattern in brackets", "{}: `{}`: шаблон в скобках бывает только у bash, edit, write_file, read_file и web_fetch"),
    ("{}: `{}`: there is no home folder for `~`", "{}: `{}`: нет домашней папки для `~`"),
    ("the change would break it: {}", "изменение сломало бы его: {}"),
    // /permissions: its tabs, the rules' places and lists, their keys.
    ("permissions", "разрешения"),
    ("what calls may do without asking, and the sandbox", "что можно без вопроса, и песочница"),
    ("Rules", "Правила"),
    ("Sandbox", "Песочница"),
    ("ask", "спрашивать"),
    ("this project", "этот проект"),
    ("all projects", "все проекты"),
    ("delete", "удалить"),
    ("allow · ask · deny", "разрешить · спрашивать · запретить"),
    ("this project · all projects", "этот проект · все проекты"),
    ("add a rule", "добавить правило"),
    ("in /permissions", "в /permissions"),
    ("press d again to delete it", "нажмите d ещё раз, чтобы удалить"),
    ("settings.json is broken, so nothing here can be changed: {}", "settings.json сломан, поэтому здесь ничего не изменить: {}"),
    ("none yet — a adds one, and “always” on a question keeps its rules here", "пока нет — a добавляет правило, а «всегда» в вопросе сохраняет правила сюда"),
    ("none — p moves a rule of this project here", "нет — p переносит сюда правило этого проекта"),
    ("none — “this session only” on a question adds them; they end with the session", "нет — их добавляет «только в этой сессии» в вопросе; они кончаются вместе с сессией"),
    ("deny wins over ask, ask over allow · kept in settings.json, out of a repository's reach", "запрет сильнее вопроса, вопрос сильнее разрешения · хранится в settings.json, вне досягаемости репозитория"),
    // What a rule picks out, and what its list does.
    ("every call of the tools named like {}", "любой вызов инструментов с именем вида {}"),
    ("every call of {}", "любой вызов {}"),
    ("commands that start with {}", "команды, начинающиеся с {}"),
    ("commands like {}", "команды вида {}"),
    ("the command {}, exactly", "ровно команда {}"),
    ("{} of the files that match {}", "{} файлов, подходящих под {}"),
    ("fetches from {} and its subdomains", "загрузки с {} и его поддоменов"),
    ("fetches of addresses like {}", "загрузки адресов вида {}"),
    ("runs without asking · plan mode still runs only what reads", "выполняется без вопроса · в режиме плана по-прежнему только чтение"),
    ("asks every time, in auto mode too", "спрашивает каждый раз, и в авто-режиме"),
    ("never runs, not even in bypass mode", "не выполняется никогда, даже без подтверждений"),
    ("it ends with the session", "кончается вместе с сессией"),
    ("added: {} · {} · {}", "добавлено: {} · {} · {}"),
    ("deleted: {}", "удалено: {}"),
    ("moved: {} → {} · {}", "перенесено: {} → {} · {}"),
    ("write it first", "сначала нужно написать"),
    ("this session's rules end with it; they cannot be deleted before", "правила этой сессии кончаются вместе с ней; удалить их раньше нельзя"),
    ("this session's rules end with it; “always” on a question keeps rules", "правила этой сессии кончаются вместе с ней; сохраняет правила «всегда» в вопросе"),
    // The sandbox tab.
    ("there is no sandbox on this system — the settings are kept and take effect on Linux", "на этой системе песочницы нет — настройки сохранятся и подействуют на Linux"),
    ("the sandbox cannot start here: {}", "песочница здесь не запускается: {}"),
    ("switched on", "вкл"),
    ("sandbox for commands", "песочница для команд"),
    ("network for commands", "сеть для команд"),
    ("sandbox for MCP servers", "песочница MCP-серверов"),
    ("language servers", "языковые серверы"),
    ("also writable for commands", "ещё доступно для записи командам"),
    ("MCP servers outside the sandbox", "MCP-серверы вне песочницы"),
    ("hidden from MCP servers too", "ещё скрыто от MCP-серверов"),
    ("add a folder", "добавить папку"),
    ("add a server", "добавить сервер"),
    ("add a path", "добавить путь"),
    ("kept in settings.json, out of a repository's reach · applied at once", "хранится в settings.json, вне досягаемости репозитория · действует сразу"),
    ("commands write only to the project, temp folders and the tools' own folders · Linux, with Landlock", "команды пишут только в проект, временные папки и папки инструментов · Linux, через Landlock"),
    ("off cuts outgoing TCP for bash, localhost included · Linux 6.7 and later", "выключенная отрезает исходящий TCP для bash, включая localhost · Linux 6.7 и новее"),
    ("MCP servers started as commands run confined and cannot read keys and logins · they keep the network anyway", "MCP-серверы, запущенные командами, работают в песочнице и не читают ключи и логины · сеть у них остаётся"),
    ("language servers check what the agent writes · they run confined like MCP servers", "языковые серверы проверяют то, что пишет агент · работают в песочнице, как MCP-серверы"),
    ("nothing changes while the sandbox for commands is off", "ничего не меняет, пока песочница для команд выключена"),
    ("commands may write here too, besides the project · ~/ is your home folder", "сюда командам тоже можно писать, кроме проекта · ~/ — домашняя папка"),
    ("a server, by its name in /mcp, that runs as it always did: outside the sandbox", "сервер, по имени из /mcp, который работает как раньше: вне песочницы"),
    ("MCP servers cannot read this either, besides keys, logins and sqwrt's own folder", "это MCP-серверы тоже не читают, кроме ключей, логинов и папки sqwrt"),
    ("saved · there is no sandbox on this system: it takes effect on Linux", "сохранено · на этой системе песочницы нет: подействует на Linux"),
    ("saved · the sandbox cannot start here: {}", "сохранено · песочница здесь не запускается: {}"),
    ("saved · the sandbox is off: commands run as they are", "сохранено · песочница выключена: команды выполняются как есть"),
    ("saved · commands run by it from now on", "сохранено · команды выполняются так с этого момента"),
    ("saved · language servers check the files of the next session", "сохранено · языковые серверы проверят файлы со следующей сессии"),
    ("{} MCP servers start again", "{} MCP-сервер перезапускается|{} MCP-сервера перезапускаются|{} MCP-серверов перезапускаются"),
    // /lang's chooser.
    ("a language…", "язык…"),
];

#[cfg(test)]
mod tests {
    use crate::i18n::{Lang, scoped, tr};

    #[test]
    fn a_broken_rule_is_told_in_russian_alone_and_from_the_settings() {
        let _ru = scoped(Lang::Ru);
        let why = sqwrt_core::Rule::parse("bash(git push").unwrap_err();
        assert_eq!(tr(&why), "`bash(git push`: шаблон должен заканчиваться на `)`");
        let home = std::env::temp_dir().join(format!("sqwrt-ru-rules-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(crate::settings::path(&home), r#"{ "permissions": { "deny": ["bash(git push"] } }"#).unwrap();
        let broken = crate::settings::check(&home).unwrap_err().to_string();
        assert!(tr(&broken).ends_with(": permissions.deny: `bash(git push`: шаблон должен заканчиваться на `)`"), "{}", tr(&broken));
        let _ = std::fs::remove_dir_all(&home);
    }
}
