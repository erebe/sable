//! Copy the browser's selection, never replay host deletions at a new destination.

use super::{Merger, transfer};
use crate::changes::{self, Change, Op, metadata};
use anyhow::{Context, Result, ensure};
use rustix::fs::{Access, access};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};

/// The source is always a host path in the upper tree. The relative name comes
/// from the displayed tree, which can span several remapped overlays.
#[derive(Debug)]
pub(in crate::command) struct CopyFile {
    pub source: Change,
    pub relative: PathBuf,
}

#[derive(Debug)]
pub(in crate::command) struct CopyTo {
    pub directory: PathBuf,
    pub files: Vec<CopyFile>,
}

/// Which files already exist matters at confirmation time, even with force on.
#[derive(Debug)]
pub(in crate::command) struct CopyPreview {
    pub request: CopyTo,
    pub overwrites: HashSet<PathBuf>,
}

impl Merger {
    /// Preview without creating even an empty destination directory.
    pub(in crate::command) fn preview_copy(
        &self,
        scope: &Path,
        request: CopyTo,
    ) -> Result<CopyPreview> {
        let overwrites = self.check_copy(scope, &request)?;
        Ok(CopyPreview {
            request,
            overwrites,
        })
    }

    /// Check the exact selected entries and their targets again under the new lock.
    /// This is a copy, not a full merge: never advance the sandbox baseline.
    pub(in crate::command) fn copy_to(&self, scope: &Path, preview: &CopyPreview) -> Result<()> {
        let request = &preview.request;
        ensure!(
            self.check_copy(scope, request)? == preview.overwrites,
            "destination changed since preview, retry Merge to"
        );
        let upper = self.sandbox.upper();
        // One manifest per mapping, not one process per file. A nested mount can
        // change the leading components on either side, but not the filename.
        let mut groups = BTreeMap::<_, Vec<&Path>>::new();
        for file in &request.files {
            let mut source = file.source.path.as_path();
            let mut prefix = file.relative.as_path();
            while prefix.file_name().is_some() && prefix.file_name() == source.file_name() {
                source = source.parent().context("missing source parent")?;
                prefix = prefix.parent().context("missing target parent")?;
            }
            groups
                .entry((source, prefix))
                .or_default()
                .push(file.relative.strip_prefix(prefix)?);
        }
        for ((source, prefix), paths) in groups {
            let destination = request.directory.join(prefix);
            let from = upper.join(source.strip_prefix("/")?);
            transfer(&from, &destination, paths.into_iter(), || {
                fs::create_dir_all(&destination)
                    .with_context(|| format!("creating {}", destination.display()))
            })
            .with_context(|| format!("copying to {}", destination.display()))?;
        }
        Ok(())
    }

    fn check_copy(&self, scope: &Path, request: &CopyTo) -> Result<HashSet<PathBuf>> {
        ensure!(
            request.directory.is_absolute()
                && !request
                    .directory
                    .components()
                    .any(|c| c == Component::ParentDir),
            "expected an absolute destination without '..'"
        );
        ensure!(!request.files.is_empty(), "no files to copy");
        let upper = self.sandbox.upper();
        let scan = changes::scan(&upper, scope)?;
        let current: HashMap<_, _> = scan.iter().map(|c| (&c.path, c)).collect();
        let targets: HashSet<_> = request.files.iter().map(|f| f.relative.as_path()).collect();
        ensure!(
            targets.len() == request.files.len(),
            "multiple changes have the same destination"
        );
        let mut overwrites = HashSet::new();
        for CopyFile { source, relative } in &request.files {
            ensure!(
                current.get(&source.path) == Some(&source)
                    && !source.directory
                    && source.op != Op::Delete,
                "selection changed, rescan before copying {}",
                source.path.display()
            );
            ensure!(
                relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                    && relative.file_name() == source.path.file_name()
                    && !relative.ancestors().skip(1).any(|p| targets.contains(p)),
                "invalid or overlapping copy destination {}",
                relative.display()
            );
            let kind = upper
                .join(source.path.strip_prefix("/")?)
                .symlink_metadata()?
                .file_type();
            ensure!(
                kind.is_file() || kind.is_symlink(),
                "cannot copy special file {}",
                source.path.display()
            );
            let target = request.directory.join(relative);
            ensure!(
                !target.starts_with(&self.store_root) && !self.store_root.starts_with(&target),
                "refusing to overwrite the sandbox store via {}",
                target.display()
            );
            check_parents(&target)?;
            if let Some(meta) = metadata(&target)? {
                ensure!(
                    meta.is_file(),
                    "refusing to overwrite non-file {}",
                    target.display()
                );
                overwrites.insert(relative.clone());
            }
        }
        Ok(overwrites)
    }
}

/// Reject even dangling symlinks. rsync must never follow an existing path
/// component out of the selected directory or back into the sandbox store.
fn check_parents(target: &Path) -> Result<()> {
    let mut parent = Path::new("/");
    let directory = target.parent().context("missing target parent")?;
    for path in directory.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let Some(meta) = metadata(path)? else { break };
        ensure!(
            meta.is_dir(),
            "not a directory or a symlink in destination: {}",
            path.display()
        );
        parent = path;
    }
    access(parent, Access::WRITE_OK | Access::EXEC_OK)
        .with_context(|| format!("cannot write to {}", parent.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Mode, Store};
    use std::os::unix::fs::symlink;

    fn merger(root: &Path) -> Result<Merger> {
        let store = Store::new(&root.join("store"))?;
        let sandbox = store.open("demo", Mode::Create)?;
        Merger::new(&store, sandbox)
    }

    fn file(root: &Path, path: &str, relative: &str) -> CopyFile {
        CopyFile {
            source: Change {
                path: root.join(path),
                op: Op::Add,
                directory: false,
            },
            relative: relative.into(),
        }
    }

    #[test]
    fn copies_only_selected_files_across_overlays_without_moving_the_baseline() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let merger = merger(root)?;
        let baseline = merger.sandbox.baseline()?;
        let upper = merger.sandbox.upper().join(root.strip_prefix("/")?);
        fs::create_dir_all(upper.join("app/nested"))?;
        fs::create_dir_all(upper.join("other"))?;
        fs::write(upper.join("app/nested/a b"), "contents")?;
        fs::write(upper.join("app/not selected"), "leave out")?;
        symlink("../nested/a b", upper.join("other/link"))?;
        let directory = root.join("review/new");
        let request = CopyTo {
            directory: directory.clone(),
            files: vec![
                file(root, "app/nested/a b", "nested/a b"),
                file(root, "other/link", "remapped/link"),
            ],
        };
        let preview = merger.preview_copy(root, request)?;
        assert!(!directory.exists());
        merger.copy_to(root, &preview)?;
        assert_eq!(
            fs::read_to_string(directory.join("nested/a b"))?,
            "contents"
        );
        assert_eq!(
            directory.join("remapped/link").read_link()?,
            Path::new("../nested/a b")
        );
        assert!(!directory.join("not selected").exists());
        assert!(!root.join("app").exists());
        assert_eq!(merger.sandbox.baseline()?, baseline);
        Ok(())
    }

    #[test]
    fn refuses_unsafe_destinations_and_rechecks_before_writing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let merger = merger(root)?;
        let upper = merger.sandbox.upper().join(root.strip_prefix("/")?);
        fs::create_dir_all(&upper)?;
        fs::write(upper.join("file"), "new")?;
        let preview = |directory: &str, relative: &str| {
            merger.preview_copy(
                root,
                CopyTo {
                    directory: root.join(directory),
                    files: vec![file(root, "file", relative)],
                },
            )
        };
        symlink(root, root.join("alias"))?;
        symlink(root.join("missing"), root.join("dangling"))?;
        for path in ["store/demo", "alias", "dangling", "folder/.."] {
            assert!(preview(path, "file").is_err(), "{path}");
        }
        assert!(preview("out", "../file").is_err());
        let pending = preview("out", "file")?;
        fs::create_dir(root.join("out"))?;
        let target = root.join("out/file");
        fs::write(&target, "original")?;
        assert!(merger.copy_to(root, &pending).is_err());
        let overwrite = preview("out", "file")?;
        assert!(overwrite.overwrites.contains(Path::new("file")));
        fs::remove_file(upper.join("file"))?;
        assert!(merger.copy_to(root, &overwrite).is_err());
        assert_eq!(fs::read_to_string(&target)?, "original");
        fs::write(upper.join("file"), "edited")?;
        merger.copy_to(root, &preview("out", "file")?)?;
        assert_eq!(fs::read_to_string(&target)?, "edited");
        Ok(())
    }
}
