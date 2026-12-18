//! Landlock backend.

use super::Policy;
use landlock::{
    ABI, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, RestrictionStatus, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetStatus,
};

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
    let mut grant: Vec<&std::path::Path> = vec![];

    if policy.write_all {
        grant.push(std::path::Path::new("/"));
    } else {
        grant.push(std::path::Path::new("/dev/null"));
        grant.push(std::path::Path::new("/dev/tty"));
        grant.extend(policy.write_paths.iter().map(|p| p.as_path()));
    }

    for path in grant {
        // A target that does not exist yet (such as a new output file) is covered through its directory.
        let target = if path.exists() { Some(path) } else { path.parent() };
        let Some(Ok(fd)) = target.map(PathFd::new) else {
            continue;
        };
        created = created
            .set_compatibility(CompatLevel::BestEffort)
            .add_rule(PathBeneath::new(fd, write))
            .map_err(|e| err(&e))?;
    }

    let status: RestrictionStatus = created.restrict_self().map_err(|e| err(&e))?;

    match status.ruleset {
        RulesetStatus::NotEnforced => Err("this kernel does not support Landlock".to_string()),
        RulesetStatus::PartiallyEnforced => {
            Err("this kernel only supports part of the Landlock restrictions".to_string())
        }
        RulesetStatus::FullyEnforced => Ok(()),
    }
}
