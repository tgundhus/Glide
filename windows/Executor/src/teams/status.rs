// Teams appends this accessibility badge before presence for some external
// contacts. It is only metadata when a complete, known status follows it.
pub(super) fn presence(status: &str) -> bool {
    let status = status
        .strip_prefix("Ekstern og ukjent ")
        .or_else(|| status.strip_prefix("External and unknown "))
        .unwrap_or(status);
    matches!(
        status,
        "Borte"
            | "Tilgjengelig"
            | "Opptatt"
            | "Ikke forstyrr"
            | "Frakoblet"
            | "I et møte"
            | "I en samtale"
            | "Straks tilbake"
            | "Away"
            | "Available"
            | "Busy"
            | "Do not disturb"
            | "Offline"
            | "In a meeting"
            | "In a call"
            | "Be right back"
    )
}
