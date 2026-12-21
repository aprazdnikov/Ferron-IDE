pub(crate) fn safe_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    !text.trim().is_empty()
        && !text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
        && ![
            "private key",
            "password",
            "secret",
            "api_key",
            "api-key",
            "apikey",
            "token",
            "bearer ",
            "authorization:",
            "ghp_",
            "github_pat_",
            "sk-",
            "akia",
            "://",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}
