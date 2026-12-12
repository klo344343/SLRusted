//! The test client advertises the version of its local schema, not a hardcoded release.
/// Fail before a connection attempt if the extracted version is unavailable or malformed.
pub(crate) fn schema_version(value: Option<&str>) -> Result<[u8; 3], String> {
    let value = value.ok_or("local game schema has no game_version")?;
    let invalid =
        || format!("invalid local game schema version {value:?}, expected major.minor.patch");
    let mut parts = value.split('.');
    let mut version = [0; 3];
    for byte in &mut version {
        *byte = parts
            .next()
            .and_then(|part| part.parse().ok())
            .ok_or_else(invalid)?;
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(version)
}
