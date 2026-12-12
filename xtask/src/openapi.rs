//! `cargo xtask openapi`: writes the API's OpenAPI document to `openapi.json`.
//!
//! `cargo xtask openapi --check` writes nothing and fails if the committed file
//! differs from what the code generates. CI runs it, so the SDKs in `sdks/` (which
//! are generated from that file) can never describe a different API from the server.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail};

/// The committed document, at the repository root.
fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../openapi.json")
}

/// The document as committed: pretty JSON, keys in the order the generator emits
/// them, and a final newline.
fn render() -> Result<String> {
    let mut json = serde_json::to_string_pretty(&undercroft_api::openapi())
        .context("serialising the OpenAPI document")?;
    json.push('\n');
    Ok(json)
}

/// Writes `openapi.json`, or with `check` only compares it.
pub fn run(check: bool) -> Result<()> {
    let path = path();
    let generated = render()?;
    if check {
        let committed =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        if committed != generated {
            bail!(
                "openapi.json is out of date with the code: run `cargo xtask openapi` \
                 and commit the result"
            );
        }
        println!("openapi.json is up to date");
    } else {
        fs::write(&path, generated).with_context(|| format!("writing {}", path.display()))?;
        println!("wrote openapi.json");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_renders_the_same_every_time() {
        assert_eq!(render().unwrap(), render().unwrap());
    }

    #[test]
    fn the_document_names_every_v1_route() {
        let doc: serde_json::Value = serde_json::from_str(&render().unwrap()).unwrap();
        for route in [
            "/v1/report",
            "/v1/report/stream",
            "/v1/reports",
            "/v1/reports/{id}",
            "/v1/sources",
            "/v1/postcodes/{postcode}/addresses",
        ] {
            assert!(doc["paths"].get(route).is_some(), "missing {route}");
        }
    }
}
