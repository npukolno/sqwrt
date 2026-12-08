//! Permission rules and the sandbox: `/permissions`, the approval dialog's choices.

pub(super) const T: &[(&str, &str)] = &[
    // Why a call is asked about, from sqwrt-core's rules (looked up with `tr`).
    ("matches the ask rule {}", "подходит под правило ask {}"),
    // "Always" on an approval saves rules for the project.
    ("always allowed: {}", "теперь всегда разрешено: {}"),
    ("always allowed in {}: {}", "теперь всегда разрешено в {}: {}"),
    ("Always allow {}", "Всегда разрешать {}"),
    ("could not save the rules: {}", "не удалось сохранить правила: {}"),
];
