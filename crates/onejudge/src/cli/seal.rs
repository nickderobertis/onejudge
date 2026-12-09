//! Which confidentiality domain a plan's conversation is sealed in, and the
//! refusals that keep one conversation in one domain (`docs/sealed.md`).
//!
//! The simulated user reads every word the worker writes, so a conversation is
//! sealed only if every side of it is. Each harness side's domain is read
//! through oneharness's own config loading — the files that side's turns will
//! name, layered exactly as the run layers them, with `ONEHARNESS_DOMAIN`
//! applied as oneharness applies it — and nothing here decides what a domain
//! means: a domain is a name and oneharness's policy for it.

use std::path::Path;

use oneharness_core::io::confidentiality::Domain;

use super::config::{ProviderKind, ProviderSpec};
use super::CliError;
use crate::idle_compact::SideConfigs;

/// One harness side of a conversation and the domain it resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideDomain {
    /// `worker`, or `judge[<label>]`.
    pub side: String,
    /// The domain the side's oneharness configuration seals it in, or `None`
    /// for an unsealed side.
    pub domain: Option<String>,
}

/// Each side of a conversation whose sides resolved to different domains: the
/// worker first, then every harness judge in list order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedSides(pub Vec<SideDomain>);

impl std::fmt::Display for SealedSides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, resolved) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            write!(
                f,
                "{}={}",
                resolved.side,
                resolved.domain.as_deref().unwrap_or("none")
            )?;
        }
        Ok(())
    }
}

/// One leaf backend of a plan and the party it plays.
struct Side<'a> {
    /// `worker`, or `judge[<label>]`.
    name: String,
    /// The label a refusal names: `worker`, or the judge's own.
    label: String,
    worker: bool,
    spec: &'a ProviderSpec,
}

/// Every leaf backend `provider` holds: the worker side first, then each judge
/// in list order.
fn sides(provider: &ProviderSpec) -> Vec<Side<'_>> {
    fn judge<'a>(label: &str, spec: &'a ProviderSpec, into: &mut Vec<Side<'a>>) {
        match spec {
            // A judge that is itself a split judges with every backend it holds.
            ProviderSpec::Split { skill, judges, .. } => {
                judge(label, skill, into);
                for inner in judges {
                    judge(label, &inner.provider, into);
                }
            }
            leaf => into.push(Side {
                name: format!("judge[{label}]"),
                label: label.to_string(),
                worker: false,
                spec: leaf,
            }),
        }
    }
    fn worker<'a>(spec: &'a ProviderSpec, into: &mut Vec<Side<'a>>) {
        match spec {
            ProviderSpec::Split { skill, .. } => worker(skill, into),
            leaf => into.push(Side {
                name: "worker".to_string(),
                label: "worker".to_string(),
                worker: true,
                spec: leaf,
            }),
        }
    }
    let mut all = Vec::new();
    worker(provider, &mut all);
    match provider {
        ProviderSpec::Split { judges, .. } => {
            for entry in judges {
                judge(&entry.label, &entry.provider, &mut all);
            }
        }
        // One backend playing both parties: its judge side has no label of its
        // own, so it takes the one a judge of its kind defaults to.
        leaf => judge(leaf.kind().as_str(), leaf, &mut all),
    }
    all
}

/// What one side's configuration says, as far as it could be read.
enum Loaded {
    /// Not a harness side: it has no oneharness configuration.
    NotHarness,
    /// The configuration the side's turns run under.
    Config(Box<oneharness_core::domain::config::FileConfig>),
    /// oneharness could not load it; carries the refusal naming the side.
    Unreadable(String),
}

/// The configuration one harness side's turns run under in `worktree`, loaded
/// as oneharness loads it.
fn harness_config(side: &Side<'_>, worktree: &Path) -> Loaded {
    let ProviderSpec::Oneharness {
        worker_config,
        judge_config,
        ..
    } = side.spec
    else {
        return Loaded::NotHarness;
    };
    let configs = if side.worker {
        SideConfigs::Worker(worker_config.clone())
    } else {
        SideConfigs::Evaluator(crate::oneharness::cli_judge_config(judge_config.as_deref()))
    };
    let unreadable = |what: String| {
        Loaded::Unreadable(format!(
            "the oneharness configuration of side {} could not be read, so the conversation \
             cannot be shown to hold one domain: {what}",
            side.name
        ))
    };
    let files = match crate::oneharness::side_configs(&configs, worktree) {
        Ok(files) => files,
        Err(e) => return unreadable(e.to_string()),
    };
    match layered(&files, worktree) {
        Ok(config) => Loaded::Config(Box::new(config)),
        Err(e) => unreadable(e),
    }
}

/// `files` layered as oneharness layers them, its environment overrides read
/// from the environment this process was started with — never from a live
/// area onejudge exported for another conversation of the same process.
fn layered(
    files: &[std::path::PathBuf],
    worktree: &Path,
) -> Result<oneharness_core::domain::config::FileConfig, String> {
    use oneharness_core::domain::config::{from_env, merge, FileConfig, ENV_SOURCE};
    let layers = oneharness_core::io::config::load_layers(files, false, worktree)
        .map_err(|e| e.to_string())?;
    let mut config = layers
        .into_iter()
        .filter(|(source, _)| source != ENV_SOURCE)
        .fold(FileConfig::default(), |config, (_, layer)| {
            merge(config, layer)
        });
    if let Some(environment) = from_env(crate::sealed::ambient)? {
        config = merge(config, environment);
    }
    Ok(config)
}

/// The domain `provider`'s conversation is sealed in when its sides run in
/// `worktree`, or `None` for an unsealed one.
///
/// # Errors
/// [`CliError::SealedSideRefused`] when the conversation is sealed — by any
/// harness side's configuration naming a `domain`, or by `ONEHARNESS_DOMAIN` in
/// this process's environment — and holds a `kind: command` worker or a `kind:
/// llmlint` judge, which choose their own harness and model and so cannot be
/// held to the domain or its billing; [`CliError::SealedSidesDiffer`] when two
/// harness sides resolve to different domains, a sealed side beside an unsealed
/// one included; [`CliError::Config`] when the conversation is sealed and a
/// side's configuration cannot be read — its domain is then unknown — or names
/// something a sealed conversation cannot honour.
///
/// A plan no readable side seals resolves to `None` whatever else is wrong with
/// it, exactly as it did before domains existed: a side whose configuration
/// cannot be read fails on its own first call, naming it.
pub(crate) fn resolve(
    provider: &ProviderSpec,
    worktree: &Path,
) -> Result<Option<Domain>, CliError> {
    let sides = sides(provider);
    let loaded: Vec<Loaded> = sides
        .iter()
        .map(|side| harness_config(side, worktree))
        .collect();
    let from_environment =
        crate::sealed::ambient("ONEHARNESS_DOMAIN").is_some_and(|name| !name.is_empty());
    let sealed = from_environment
        || loaded
            .iter()
            .any(|side| matches!(side, Loaded::Config(config) if config.domain.is_some()));
    if !sealed {
        return Ok(None);
    }

    // Before anything else: a side that could carry the conversation out of the
    // domain is refused whatever the other sides resolve to.
    for side in &sides {
        let kind = side.spec.kind();
        if (side.worker && kind == ProviderKind::Command) || kind == ProviderKind::Llmlint {
            return Err(CliError::SealedSideRefused {
                kind,
                label: side.label.clone(),
            });
        }
    }

    // A sealed conversation with a side whose domain cannot be read is not one
    // conversation in one domain: refused, naming the side.
    if let Some(refusal) = loaded.iter().find_map(|side| match side {
        Loaded::Unreadable(refusal) => Some(refusal.clone()),
        _ => None,
    }) {
        return Err(CliError::Config(refusal));
    }

    let resolved: Vec<SideDomain> = sides
        .iter()
        .zip(&loaded)
        .filter_map(|(side, config)| match config {
            Loaded::Config(config) => Some(SideDomain {
                side: side.name.clone(),
                domain: config.domain.clone(),
            }),
            _ => None,
        })
        .collect();
    if resolved
        .windows(2)
        .any(|pair| pair[0].domain != pair[1].domain)
    {
        return Err(CliError::SealedSidesDiffer(SealedSides(resolved)));
    }

    for side in &sides {
        if let ProviderSpec::Oneharness {
            bin, mock_harness, ..
        } = side.spec
        {
            // Only the linked engine, in process, hands a caller inside the
            // domain a turn's content; a spawned `oneharness` prints its outward
            // shape, and the mock responder is delivered by spawning one.
            if bin.is_some() || !mock_harness.is_empty() {
                return Err(CliError::Config(format!(
                    "side {} names an `oneharness` binary or a `mock_harness`, which run the \
                     turn in a spawned `oneharness`; a sealed conversation runs oneharness in \
                     process, so drop `bin` and `mock_harness`",
                    side.name
                )));
            }
        }
    }

    // The worker is a harness side here (a command worker was refused above),
    // and every harness side resolved to the domain it did.
    let Some(config) = sides
        .iter()
        .zip(&loaded)
        .find_map(|(side, config)| match config {
            Loaded::Config(config) if side.worker => Some(config),
            _ => None,
        })
    else {
        return Ok(None);
    };
    let name = config.domain.clone().unwrap_or_default();
    Domain::from_config(config)
        .map_err(|error| CliError::Seal(crate::SealError::domain(&name, &error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differing_sides_render_each_side_and_its_domain() {
        let side = |side: &str, domain: Option<&str>| SideDomain {
            side: side.into(),
            domain: domain.map(String::from),
        };
        let sides = SealedSides(vec![
            side("worker", Some("acme")),
            side("judge[review]", None),
            side("judge[scan]", Some("other")),
        ]);
        assert_eq!(
            CliError::SealedSidesDiffer(sides).to_string(),
            "sealed sides differ: worker=acme judge[review]=none judge[scan]=other"
        );
    }

    #[test]
    fn the_sealed_doc_shows_the_refusals_as_this_build_words_them() {
        let doc = include_str!("../../../../docs/sealed.md");
        let side = |side: &str, domain: Option<&str>| SideDomain {
            side: side.into(),
            domain: domain.map(String::from),
        };
        for refusal in [
            CliError::SealedSidesDiffer(SealedSides(vec![
                side("worker", Some("acme")),
                side("judge[review]", None),
            ])),
            CliError::SealedSideRefused {
                kind: ProviderKind::Command,
                label: "worker".into(),
            },
            CliError::SealedSideRefused {
                kind: ProviderKind::Llmlint,
                label: "lint".into(),
            },
        ] {
            assert!(
                doc.contains(&refusal.to_string()),
                "docs/sealed.md does not show `{refusal}`"
            );
        }
    }

    #[test]
    fn a_refused_side_is_named_by_kind_and_label() {
        assert_eq!(
            CliError::SealedSideRefused {
                kind: ProviderKind::Command,
                label: "worker".into()
            }
            .to_string(),
            "sealed conversation refuses command side worker: it cannot be sealed"
        );
    }
}
