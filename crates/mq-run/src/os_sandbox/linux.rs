//! Landlock backend.

use super::Policy;
use landlock::{
    ABI, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, RestrictionStatus, Ruleset, RulesetAttr,
    RulesetCreated, RulesetCreatedAttr, RulesetStatus,
};
use std::path::Path;

pub(super) fn apply(policy: &Policy) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| e.to_string();
    let write = AccessFs::from_write(ABI::V3);
    let mut handled = AccessFs::from_write(ABI::V3);

    if !policy.run {
        handled |= AccessFs::Execute;
    }

    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(handled)
        .map_err(|e| err(&e))?;

    if !policy.net {
        ruleset = ruleset
            .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)
            .map_err(|e| err(&e))?;
    }

    let mut created = ruleset.create().map_err(|e| err(&e))?;
    let mut skipped: Vec<String> = vec![];
    let mut grant = |created: RulesetCreated, path: &Path, required: bool| -> Result<RulesetCreated, String> {
        // A target that does not exist yet (such as a new output file) is covered through its directory.
        let target = if path.exists() { Some(path) } else { path.parent() };
        let Some(Ok(fd)) = target.map(PathFd::new) else {
            if required {
                skipped.push(format!(
                    "cannot grant write access to `{}`: `{}` does not exist",
                    path.display(),
                    target.unwrap_or(path).display()
                ));
            }
            return Ok(created);
        };
        created
            .set_compatibility(CompatLevel::BestEffort)
            .add_rule(PathBeneath::new(fd, write))
            .map_err(|e| e.to_string())
    };

    if policy.write_all {
        created = grant(created, Path::new("/"), true)?;
    } else {
        for device in ["/dev/null", "/dev/tty"] {
            created = grant(created, Path::new(device), false)?;
        }
        for path in &policy.write_paths {
            created = grant(created, path, true)?;
        }
    }

    let status: RestrictionStatus = created.restrict_self().map_err(|e| err(&e))?;

    if !skipped.is_empty() {
        return Err(skipped.join("; "));
    }

    match status.ruleset {
        RulesetStatus::NotEnforced => Err("this kernel does not support Landlock".to_string()),
        RulesetStatus::PartiallyEnforced => {
            Err("this kernel only supports part of the Landlock restrictions".to_string())
        }
        RulesetStatus::FullyEnforced => Ok(()),
    }
}
