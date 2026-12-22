//! Expand application names into existing XDG user directories.

use anyhow::{Context, Result, ensure};
use std::{fs, io::ErrorKind, path::PathBuf};

pub(crate) fn discover(programs: &[String], roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
    ensure!(!programs.is_empty(), "xdg requires at least one program");
    ensure!(!roots.is_empty(), "cannot determine home directory for xdg");
    let mut paths = Vec::new();
    for program in programs {
        ensure!(
            !matches!(program.as_str(), "" | "." | "..") && !program.contains('/'),
            "expected a single program name in xdg, got {program:?}"
        );
        for root in roots {
            let path = root.join(program);
            // Repeated names or coincident XDG roots must not mount the same upper twice.
            if paths.contains(&path) {
                continue;
            }
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => paths.push(path),
                Ok(_) => (),
                Err(err) if err.kind() == ErrorKind::NotFound => (),
                Err(err) => {
                    return Err(err).with_context(|| format!("inspecting {}", path.display()));
                }
            }
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_program_order_and_skips_files_missing_and_duplicate_paths() -> Result<()> {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".config");
        let data = home.path().join(".local/share");
        let expected = [config.join("nvim"), data.join("nvim"), config.join("fish")];
        for path in &expected {
            fs::create_dir_all(path)?;
        }
        fs::write(data.join("fish"), "a file")?;
        let roots = [config.clone(), data, config];
        let programs = ["nvim", "missing", "fish", "nvim"].map(String::from);
        assert_eq!(discover(&programs, &roots)?, expected);
        Ok(())
    }
}
