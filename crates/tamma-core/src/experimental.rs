/// Parses enabled experimental flags from CLI arguments (`--experimental=a,b` or
/// `--experimental a,b`) and an optional `TAMMA_EXPERIMENTAL` environment variable.
/// Returns a sorted, deduplicated lowercase list.
pub fn parse_experimental_flags<I, S>(args: I, env_val: Option<&str>) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut set = std::collections::BTreeSet::new();
    let mut ingest = |raw: &str| {
        for part in raw.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if !trimmed.is_empty()
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                set.insert(trimmed);
            }
        }
    };
    if let Some(v) = env_val {
        ingest(v);
    }
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let a = arg.as_ref();
        if let Some(rest) = a.strip_prefix("--experimental=") {
            ingest(rest);
        } else if a == "--experimental" {
            if let Some(next) = iter.next() {
                ingest(next.as_ref());
            }
        }
    }
    set.into_iter().collect()
}
