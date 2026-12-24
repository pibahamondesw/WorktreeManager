use std::process::Command;

pub const GIT_ENV_SCRUB: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

pub fn git_command() -> Command {
    let mut command = Command::new("git");
    crate::platform::hide_console(&mut command);
    for variable in GIT_ENV_SCRUB {
        command.env_remove(variable);
    }
    #[cfg(any(test, feature = "test-support"))]
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_ignores_the_repository_variables_it_inherits() {
        let command = git_command();
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_str().unwrap())
            .collect();
        for variable in GIT_ENV_SCRUB {
            assert!(removed.contains(variable), "{variable} is inherited");
        }
    }
}
