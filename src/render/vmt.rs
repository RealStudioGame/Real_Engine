//! Valve Material Type (`.vmt`).
//!
//! A `.vmt` is a shader name and a KeyValues block. The two keys this engine
//! acts on today are `$basetexture`, which names the `.vtf` to put on the
//! surface, and `include`, which turns the file into a patch of another one:
//!
//! ```text
//! "LightmappedGeneric"
//! {
//!     "$basetexture" "concrete/concretefloor001a"
//!     "$surfaceprop" "concrete"
//! }
//! ```
//!
//! Everything else - `$bumpmap`, `$phongexponent`, `$envmap` - is kept in the
//! block so a later pass can use it without re-reading the file. The PBR
//! shader this engine uses does not have a Source shader's parameters, so the
//! base texture is the honest intersection of the two material systems.

use std::path::{Path, PathBuf};

use crate::core::keyvalues::{self, Block, KvError};

/// One parsed material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vmt {
    /// The shader the material asks for, e.g. `LightmappedGeneric`.
    pub shader: String,
    /// Every key and block inside the shader.
    pub block: Block,
}

impl Vmt {
    /// The texture this material draws, if it names one.
    pub fn basetexture(&self) -> Option<&str> {
        self.block
            .get("$basetexture")
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// The bump/normal map, if it names one.
    pub fn bumpmap(&self) -> Option<&str> {
        self.block
            .get("$bumpmap")
            .or_else(|| self.block.get("$normalmap"))
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// The `include` a patch material points at.
    pub fn include(&self) -> Option<&str> {
        self.block
            .get("include")
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// Whether this is a patch of another material rather than a whole one.
    pub fn is_patch(&self) -> bool {
        self.shader.eq_ignore_ascii_case("patch")
    }

    /// Any key, matched case-insensitively.
    pub fn key(&self, key: &str) -> Option<&str> {
        self.block.get(key)
    }
}

/// Parse `.vmt` text.
pub fn parse(text: &str) -> Result<Vmt, KvError> {
    let (shader, block) = keyvalues::parse_with_root(text)?;
    Ok(Vmt { shader, block })
}

/// Read a `.vmt` from disk.
pub fn read(path: &Path) -> Result<Vmt, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Follow a `patch` material to the file it includes.
///
/// The include is a path relative to `materials/`: `include
/// "materials/brick/base.vmt"` may or may not repeat the directory, so both
/// spellings are tried. The loop is bounded: a cycle of patches is a broken
/// material, not a reason to hang the loader.
pub fn resolve_patch(_path: &Path, vmt: &Vmt, roots: &[PathBuf]) -> Result<Vmt, String> {
    let mut current = vmt.clone();
    for _ in 0..8 {
        if !current.is_patch() {
            return Ok(current);
        }
        let Some(include) = current.include() else {
            // A patch with no include has no base texture of its own. Returning
            // it is better than failing the whole material: its keys still
            // override whatever the caller had.
            return Ok(current);
        };
        let include = include.replace('\\', "/");
        let relative = include.trim_start_matches('/');
        let relative = relative.strip_prefix("materials/").unwrap_or(relative);
        let candidates = [
            relative.to_string(),
            format!("{relative}.vmt"),
            format!("materials/{relative}.vmt"),
        ];
        let mut next_path = None;
        for root in roots {
            for candidate in &candidates {
                let candidate = root.join(candidate);
                if candidate.is_file() {
                    next_path = Some(candidate);
                    break;
                }
            }
            if next_path.is_some() {
                break;
            }
        }
        let Some(next_path) = next_path else {
            return Ok(current);
        };
        // A patch without an explicit base texture inherits the included
        // material's; the include's own keys are the base and this file's keys
        // override them. Source's `get` keeps the first value for a key, so the
        // override has to remove the base entry rather than append after it.
        let mut base = read(&next_path)?;
        for entry in current.block.entries {
            match entry {
                keyvalues::Entry::Value { key, value } => {
                    if key.eq_ignore_ascii_case("include") {
                        continue;
                    }
                    base.block.entries.retain(|existing| match existing {
                        keyvalues::Entry::Value { key: old, .. } => {
                            !old.eq_ignore_ascii_case(&key)
                        }
                        keyvalues::Entry::Block { .. } => true,
                    });
                    base.block.entries.push(keyvalues::Entry::Value { key, value });
                }
                other => base.block.entries.push(other),
            }
        }
        current = base;
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_texture_is_read() {
        let vmt = parse(
            r#"
            "LightmappedGeneric"
            {
                "$basetexture" "concrete/concretefloor001a"
                "$surfaceprop" "concrete"
            }
            "#,
        )
        .expect("parses");
        assert_eq!(vmt.shader, "LightmappedGeneric");
        assert_eq!(vmt.basetexture(), Some("concrete/concretefloor001a"));
        assert_eq!(vmt.key("$surfaceprop"), Some("concrete"));
    }

    #[test]
    fn the_basetexture_key_is_case_insensitive() {
        let vmt = parse(r#""VertexLitGeneric" { "$BaseTexture" "wood/plank" }"#)
            .expect("parses");
        assert_eq!(vmt.basetexture(), Some("wood/plank"));
    }

    #[test]
    fn a_patch_names_its_include() {
        let vmt = parse(
            r#""patch" { include "materials/metal/base.vmt" include "materials/metal/dark.vmt" }"#,
        )
        .expect("parses");
        assert!(vmt.is_patch());
        // The first value wins, which is what a patch with two includes means.
        assert_eq!(vmt.include(), Some("materials/metal/base.vmt"));
    }
}
