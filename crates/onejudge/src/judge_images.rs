//! Which images a judge-side turn attaches, chosen from the evidence it judges:
//! every image named as an artifact, then every image the worktree's change adds
//! or modifies, up to what each harness of the judge's chain carries in one turn.
//! `docs/judges.md` is the contract.
//!
//! oneharness owns everything past the choice — the label, the order's delivery,
//! the cutting, and every harness's limit — so the cap here is only ever the
//! answer of [`images_fitting`], never a number of onejudge's.

use std::path::{Component, Path, PathBuf};

use oneharness_core::domain::harness::HarnessIdentity;
use oneharness_core::domain::lean::{image_count_refusal, ImageFormat, ImageInput};
use oneharness_core::errors::OneharnessError;
use oneharness_core::io::lean::{images_fitting, read_images};

use crate::error::{Error, ProviderErrorKind, Result};
use crate::judge_input::canonical;
use crate::provider::{hardened_git, hardened_git_bytes, EvidenceContext};

/// The commit a conversation's change is measured from: the one its worktree's
/// `HEAD` named when the conversation opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangeBase(String);

impl ChangeBase {
    /// The base of a conversation opening over `worktree` now, or `None` when the
    /// worktree is in no Git repository. A repository with no commit yet is
    /// measured from the empty tree.
    pub(crate) fn of(worktree: &str) -> Result<Option<Self>> {
        if let Err(error) = hardened_git(worktree, &["rev-parse", "--show-cdup"]) {
            // Git 2.56 words a `.git` file whose repository is gone differently.
            let said = error.to_string();
            let in_none = [
                "not a git repository",
                "gitfile does not point to a valid repository",
            ];
            return if in_none.iter().any(|words| said.contains(words)) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let base = hardened_git(
            worktree,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        )
        .or_else(|_| hardened_git(worktree, &["hash-object", "-t", "tree", "--stdin"]))?;
        Ok(Some(Self(base.trim().to_string())))
    }
}

/// The images one judge-side turn is handed, and the ones it is told it was not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct JudgeImages {
    /// The absolute path of each attached image, in the order attached.
    pub(crate) attached: Vec<PathBuf>,
    /// Each change-set image left out, as the prompt lists it, in path order.
    pub(crate) omitted: Vec<String>,
}

impl JudgeImages {
    /// The path `artifact` is attached as, when it is one of the attached images.
    pub(crate) fn attached_as(&self, artifact: &Path) -> Option<&Path> {
        let path = resolved(artifact);
        self.attached
            .iter()
            .find(|image| **image == path)
            .map(PathBuf::as_path)
    }
}

/// Choose the images of one judge-side turn over `evidence`, whose change is
/// measured from `base`, for a judge whose configuration selects `chain`.
///
/// # Errors
/// When the images named as artifacts are more than the chain carries in one
/// turn, when Git cannot answer what changed, or when an image cannot be read.
pub(crate) fn select(
    evidence: &EvidenceContext<'_>,
    base: Option<&ChangeBase>,
    chain: impl FnOnce() -> Vec<String>,
) -> Result<JudgeImages> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for artifact in evidence.resolved_artifacts() {
        let path = resolved(Path::new(&artifact));
        if !candidates.contains(&path) && is_image(&path) {
            candidates.push(path);
        }
    }
    let named = candidates.len();
    let mut omitted = Vec::new();
    if let (Some(worktree), Some(base)) = (evidence.worktree, base) {
        // Compared as the files they are: a repository found above the worktree is
        // named by its real path, which an artifact's spelling may reach by a link.
        let artifacts: Vec<_> = candidates.iter().map(std::fs::canonicalize).collect();
        for path in changed_images(worktree, base)? {
            let real = std::fs::canonicalize(&path);
            if artifacts
                .iter()
                .any(|named| matches!((named, &real), (Ok(named), Ok(real)) if named == real))
            {
                continue;
            }
            if is_nameable(&path) {
                candidates.push(path);
            } else {
                omitted.push(path);
            }
        }
    }
    if candidates.is_empty() {
        return Ok(JudgeImages {
            attached: candidates,
            omitted: listed(omitted),
        });
    }
    let chain = chain();
    let fitting = images_fitting(&chain, &candidates).map_err(|e| unattachable(&e))?;
    if fitting < named {
        return Err(too_many(&chain, &candidates[..named])?);
    }
    omitted.extend(candidates.split_off(fitting));
    Ok(JudgeImages {
        attached: candidates,
        omitted: listed(omitted),
    })
}

/// Every image the change from `base` leaves in the repository holding
/// `worktree`, in path order: tracked files added or modified — committed since,
/// staged or not — and untracked files Git does not ignore. A link is no image of
/// the change's own, whatever it points at.
fn changed_images(worktree: &str, base: &ChangeBase) -> Result<Vec<PathBuf>> {
    let up = hardened_git(worktree, &["rev-parse", "--show-cdup"])?;
    let root = resolved(&Path::new(worktree).join(up.trim_end_matches(['\r', '\n'])));
    let top = root.to_string_lossy();
    let mut names = hardened_git_bytes(
        &top,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=d",
            "--no-ext-diff",
            "--no-textconv",
            &base.0,
            "--",
        ],
    )?;
    names.extend(hardened_git_bytes(
        &top,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?);
    let mut names: Vec<&[u8]> = names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable();
    names.dedup();
    Ok(names
        .into_iter()
        .map(|name| root.join(file_name(name)))
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) && is_image(path)
        })
        .collect())
}

/// A name as Git printed it, as this platform spells a path.
#[cfg(unix)]
fn file_name(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;
    PathBuf::from(std::ffi::OsStr::from_bytes(name))
}

/// A name as Git printed it (UTF-8, `/`-separated), as this platform spells a path.
#[cfg(not(unix))]
fn file_name(name: &[u8]) -> PathBuf {
    String::from_utf8_lossy(name).split('/').collect()
}

/// Whether the file at `path` is, by content, an image oneharness attaches. The
/// leading bytes are read first, so a large file of any other kind is not.
fn is_image(path: &Path) -> bool {
    use std::io::Read as _;
    // Before it is opened: opening a named pipe would wait for a writer.
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut head = Vec::new();
    let sniffed = std::fs::File::open(path)
        .and_then(|file| file.take(16).read_to_end(&mut head))
        .is_ok_and(|_| ImageFormat::sniff(&head).is_some());
    sniffed && std::fs::read(path).is_ok_and(|all| ImageInput::from_bytes("", "", &all).is_some())
}

/// Whether oneharness can label an image with `path`: UTF-8, on one line.
fn is_nameable(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| !text.chars().any(char::is_control))
}

/// `path` made absolute, with any `..` in it followed.
fn resolved(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !absolute
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return absolute;
    }
    // The file's own name is kept: only the directories leading to it are followed.
    let followed = match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => canonical(parent).map(|parent| parent.join(name)),
        _ => canonical(&absolute),
    };
    followed.unwrap_or(absolute)
}

/// `paths` in path order, each on one line whatever its name holds.
fn listed(mut paths: Vec<PathBuf>) -> Vec<String> {
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            if is_nameable(&path) {
                path.display().to_string()
            } else {
                format!("{path:?}")
            }
        })
        .collect()
}

/// The error of a turn whose `named` images alone are more than `chain` carries.
fn too_many(chain: &[String], named: &[PathBuf]) -> Result<Error> {
    let images = read_images(named).map_err(|e| unattachable(&e))?;
    let mut refusals: Vec<String> = Vec::new();
    for id in chain {
        let refusal = id
            .parse::<HarnessIdentity>()
            .ok()
            .and_then(|identity| image_count_refusal(identity.base(), &images))
            .map(|refusal| refusal.to_string());
        refusals.extend(refusal.filter(|refusal| !refusals.contains(refusal)));
    }
    Ok(failed(format!(
        "{} images are named as artifacts, more than the judge's harness chain carries in one \
         turn: {}; no harness was run. Name fewer images",
        named.len(),
        refusals.join("; ")
    )))
}

fn unattachable(error: &OneharnessError) -> Error {
    failed(format!(
        "the images under evaluation could not be attached: {error}"
    ))
}

fn failed(message: String) -> Error {
    Error::provider_classified("judge-images", message, ProviderErrorKind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-pixel PNG.
    const PIXEL: &[u8] =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\
\0\0\0\x0aIDAT\x78\x9c\x63\x60\0\0\0\x02\0\x01\x48\xaf\xa4\x71\0\0\0\0IEND\xae\x42\x60\x82";

    /// A fresh Git repository with no commit.
    fn repository(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("onejudge-images-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = canonical(&dir).unwrap();
        hardened_git(dir.to_str().unwrap(), &["init", "-q"]).unwrap();
        dir
    }

    fn chosen(worktree: &Path, artifacts: &[&str]) -> JudgeImages {
        let worktree = worktree.to_str().unwrap();
        let artifacts: Vec<String> = artifacts.iter().map(ToString::to_string).collect();
        let evidence = EvidenceContext {
            worktree: Some(worktree),
            artifacts: &artifacts,
            ..EvidenceContext::default()
        };
        let base = ChangeBase::of(worktree).unwrap();
        select(&evidence, base.as_ref(), || vec!["claude-code".into()]).unwrap()
    }

    #[test]
    fn a_repository_with_no_commit_is_measured_from_nothing() {
        let dir = repository("unborn");
        std::fs::write(dir.join("staged.png"), PIXEL).unwrap();
        std::fs::write(dir.join("untracked.png"), PIXEL).unwrap();
        hardened_git(dir.to_str().unwrap(), &["add", "staged.png"]).unwrap();
        assert_eq!(
            chosen(&dir, &[]).attached,
            [dir.join("staged.png"), dir.join("untracked.png")]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_whole_repository_s_change_is_judged_from_a_directory_within_it() {
        let dir = repository("nested");
        let within = dir.join("site");
        std::fs::create_dir_all(&within).unwrap();
        std::fs::write(within.join("in.png"), PIXEL).unwrap();
        std::fs::write(dir.join("above.png"), PIXEL).unwrap();
        // `../site/in.png` is the change's own `site/in.png`: attached once, where
        // it was named.
        assert_eq!(
            chosen(&within, &["../site/in.png"]).attached,
            [within.join("in.png"), dir.join("above.png")]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_truncated_image_is_a_file_like_any_other() {
        let dir = repository("truncated");
        std::fs::write(dir.join("cut.png"), &PIXEL[..12]).unwrap();
        assert_eq!(chosen(&dir, &["cut.png"]), JudgeImages::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A name that would break the prompt's lines, and a link: the first is told of
    /// on one line, the second is no image of the change's own.
    #[cfg(unix)]
    #[test]
    fn a_name_no_label_can_carry_is_listed_and_a_link_is_not_followed() {
        let dir = repository("names");
        std::fs::write(dir.join("two\nlines.png"), PIXEL).unwrap();
        std::fs::write(dir.join("whole.png"), PIXEL).unwrap();
        std::os::unix::fs::symlink(dir.join("whole.png"), dir.join("link.png")).unwrap();
        let images = chosen(&dir, &[]);
        assert_eq!(images.attached, [dir.join("whole.png")]);
        assert_eq!(
            images.omitted,
            [format!("{:?}", dir.join("two\nlines.png"))]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_worktree_in_no_repository_has_no_change_to_measure() {
        // The filesystem's root is above every repository.
        let root = std::env::temp_dir();
        let root = root.ancestors().last().unwrap();
        assert_eq!(ChangeBase::of(root.to_str().unwrap()).unwrap(), None);
    }
}
