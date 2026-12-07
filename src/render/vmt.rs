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

use std::path::{Component, Path, PathBuf};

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
    parse(text.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("{}: {error}", path.display()))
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
        let relative = if relative
            .get(..10)
            .is_some_and(|head| head.eq_ignore_ascii_case("materials/"))
        {
            &relative[10..]
        } else {
            relative
        };
        let with_extension = if relative.to_ascii_lowercase().ends_with(".vmt") {
            relative.to_string()
        } else {
            format!("{relative}.vmt")
        };
        let candidates = [
            relative.to_string(),
            with_extension.clone(),
            format!("materials/{with_extension}"),
        ];
        let mut next_path = None;
        for root in roots {
            for candidate in &candidates {
                let relative = Path::new(candidate);
                if candidate.contains(':')
                    || relative.components().any(|part| !matches!(part, Component::Normal(_)))
                {
                    continue;
                }
                let candidate = root.join(relative);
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

        // The included material is the base. Source's `insert` only adds keys
        // that are not present, while `replace` overwrites existing keys. Direct
        // values on the patch root are treated as replacements as well.
        let mut base = read(&next_path)?;
        apply_patch(&mut base.block, &current.block);
        current = base;
    }
    if current.is_patch() {
        Err("VMT patch include chain exceeds 8 files or contains a cycle".to_string())
    } else {
        Ok(current)
    }
}

fn apply_patch(base: &mut Block, patch: &Block) {
    for entry in &patch.entries {
        match entry {
            keyvalues::Entry::Value { key, value } => {
                if !key.eq_ignore_ascii_case("include") {
                    set_value(base, key, value, true);
                }
            }
            keyvalues::Entry::Block { key, block } if key.eq_ignore_ascii_case("replace") => {
                for (key, value) in block.values() {
                    set_value(base, key, value, true);
                }
            }
            keyvalues::Entry::Block { key, block } if key.eq_ignore_ascii_case("insert") => {
                for (key, value) in block.values() {
                    set_value(base, key, value, false);
                }
            }
            // Proxy and shader-specific child blocks are outside the subset used
            // by the renderer. Keep an existing included block untouched.
            keyvalues::Entry::Block { .. } => {}
        }
    }
}

fn set_value(base: &mut Block, key: &str, value: &str, replace: bool) {
    let exists = base.entries.iter().any(|entry| match entry {
        keyvalues::Entry::Value { key: old, .. } => old.eq_ignore_ascii_case(key),
        keyvalues::Entry::Block { .. } => false,
    });
    if exists && !replace {
        return;
    }
    if replace {
        base.entries.retain(|entry| match entry {
            keyvalues::Entry::Value { key: old, .. } => !old.eq_ignore_ascii_case(key),
            keyvalues::Entry::Block { .. } => true,
        });
    }
    base.entries.push(keyvalues::Entry::Value {
        key: key.to_string(),
        value: value.to_string(),
    });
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
    fn a_patch_applies_replace_and_insert_blocks_to_its_base_material() {
        let root = std::env::temp_dir().join(format!("real_engine_vmt_patch_{}", std::process::id()));
        let materials = root.join("materials/test");
        std::fs::create_dir_all(&materials).expect("create materials tree");
        std::fs::write(
            materials.join("base.vmt"),
            r#""LightmappedGeneric" { "$basetexture" "test/old" "$surfaceprop" "concrete" }"#,
        ).expect("write base material");
        std::fs::write(
            materials.join("patch.vmt"),
            r#""patch" { include "materials/test/base.vmt" replace { "$basetexture" "test/new" } insert { "$detail" "test/detail" } }"#,
        ).expect("write patch material");
        let patch = read(&materials.join("patch.vmt")).expect("read patch");
        let resolved = resolve_patch(&materials.join("patch.vmt"), &patch, std::slice::from_ref(&root))
            .expect("resolve patch");
        assert_eq!(resolved.basetexture(), Some("test/new"));
        assert_eq!(resolved.key("$surfaceprop"), Some("concrete"));
        assert_eq!(resolved.key("$detail"), Some("test/detail"));
        std::fs::remove_dir_all(&root).ok();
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
