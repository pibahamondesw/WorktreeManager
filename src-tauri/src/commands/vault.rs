use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use super::user_file::UserFile;

/// Vault assets, embedded at build time. `vault-kit/vault/` in the repo is the
/// single source of truth: everything under it is scaffolded verbatim.
const AGENTS_MD: &str = include_str!("../../../vault-kit/vault/AGENTS.md");
const CLAUDE_MD: &str = include_str!("../../../vault-kit/vault/CLAUDE.md");
const AGENT_SETUP_MD: &str = include_str!("../../../vault-kit/vault/agent-setup.md");
const GITIGNORE: &str = include_str!("../../../vault-kit/vault/.gitignore");
const TEMPLATE_PROJECT: &str = include_str!("../../../vault-kit/vault/templates/project.md");
const TEMPLATE_INVESTIGATION: &str =
    include_str!("../../../vault-kit/vault/templates/investigation.md");
const TEMPLATE_PLAN: &str = include_str!("../../../vault-kit/vault/templates/plan.md");
const TEMPLATE_DECISION: &str = include_str!("../../../vault-kit/vault/templates/decision.md");
const TEMPLATE_TASK_LOG: &str = include_str!("../../../vault-kit/vault/templates/task-log.md");
const SCRIPT_NEW_PROJECT: &str = include_str!("../../../vault-kit/vault/scripts/new-project.sh");
const SCRIPT_ARCHIVE: &str = include_str!("../../../vault-kit/vault/scripts/archive.sh");

struct VaultFile {
    rel_path: &'static str,
    contents: &'static str,
    executable: bool,
}

/// Root `_archive/` is deliberately absent: `archive.sh` creates it lazily,
/// so an unused vault doesn't grow empty folders.
const VAULT_DIRS: &[&str] = &[
    ".obsidian",
    "projects",
    "task-logs",
    "task-logs/_archive",
    "templates",
    "scripts",
];

const VAULT_FILES: &[VaultFile] = &[
    VaultFile {
        rel_path: "AGENTS.md",
        contents: AGENTS_MD,
        executable: false,
    },
    VaultFile {
        rel_path: "CLAUDE.md",
        contents: CLAUDE_MD,
        executable: false,
    },
    VaultFile {
        rel_path: "agent-setup.md",
        contents: AGENT_SETUP_MD,
        executable: false,
    },
    VaultFile {
        rel_path: ".gitignore",
        contents: GITIGNORE,
        executable: false,
    },
    VaultFile {
        rel_path: "templates/project.md",
        contents: TEMPLATE_PROJECT,
        executable: false,
    },
    VaultFile {
        rel_path: "templates/investigation.md",
        contents: TEMPLATE_INVESTIGATION,
        executable: false,
    },
    VaultFile {
        rel_path: "templates/plan.md",
        contents: TEMPLATE_PLAN,
        executable: false,
    },
    VaultFile {
        rel_path: "templates/decision.md",
        contents: TEMPLATE_DECISION,
        executable: false,
    },
    VaultFile {
        rel_path: "templates/task-log.md",
        contents: TEMPLATE_TASK_LOG,
        executable: false,
    },
    VaultFile {
        rel_path: "scripts/new-project.sh",
        contents: SCRIPT_NEW_PROJECT,
        executable: true,
    },
    VaultFile {
        rel_path: "scripts/archive.sh",
        contents: SCRIPT_ARCHIVE,
        executable: true,
    },
];

const SUPPORT_FILES: &[VaultFile] = &[
    VaultFile {
        rel_path: "skills/task-log/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/task-log/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "scripts/new-task-note.sh",
        contents: include_str!("../../../vault-kit/scripts/new-task-note.sh"),
        executable: true,
    },
    VaultFile {
        rel_path: "scripts/archive-task-note.sh",
        contents: include_str!("../../../vault-kit/scripts/archive-task-note.sh"),
        executable: true,
    },
    VaultFile {
        rel_path: "skills/wtm/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-start-task/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-start-task/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-where-am-i/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-where-am-i/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-split-work/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-split-work/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-vault-project/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-vault-project/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-finish-task/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-finish-task/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-repo-setup/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-repo-setup/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-automation/SKILL.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-automation/reference.md",
        contents: include_str!("../../../vault-kit/skills/wtm-automation/reference.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-automation/templates.md",
        contents: include_str!("../../../vault-kit/skills/wtm-automation/templates.md"),
        executable: false,
    },
    VaultFile {
        rel_path: "skills/wtm-html-preview/SKILL.md",
        contents: include_str!("../../../vault-kit/skills/wtm-html-preview/SKILL.md"),
        executable: false,
    },
];

struct GuideSection {
    link: &'static str,
    text: &'static str,
}

const TASK_NOTE_GUIDE: &str = "\n\n## Task log storage\n\nBefore resolving or writing a task log, read [skills/task-log/SKILL.md](skills/task-log/SKILL.md). Its storage rules supersede legacy instructions about flat filenames and discarding empty notes.\n";

const WTM_SKILLS_GUIDE: &str = r#"

## WorktreeManager skills

Read the matching skill before acting. When a trigger appears, propose the skill to the user even if they did not ask for it.

| Trigger | Skill |
| --- | --- |
| About to create a worktree or branch, work in parallel, or use `wtm` | [skills/wtm/SKILL.md](skills/wtm/SKILL.md) |
| An issue to start, or a change requested outside a WTM task | [skills/wtm-start-task/SKILL.md](skills/wtm-start-task/SKILL.md) |
| A session starts or resumes inside a WTM worktree | [skills/wtm-where-am-i/SKILL.md](skills/wtm-where-am-i/SKILL.md) |
| Work grows past one PR, or a second repository needs its own PR | [skills/wtm-split-work/SKILL.md](skills/wtm-split-work/SKILL.md) |
| Work spans issues or repositories, or needs a lasting plan or decision | [skills/wtm-vault-project/SKILL.md](skills/wtm-vault-project/SKILL.md) |
| A decision or learning worth keeping, or the end of a session | [skills/task-log/SKILL.md](skills/task-log/SKILL.md) |
| The task's PR merged, or the user wants to clean up a task | [skills/wtm-finish-task/SKILL.md](skills/wtm-finish-task/SKILL.md) |
| Setup warnings, or missing dependencies or env files in a new worktree | [skills/wtm-repo-setup/SKILL.md](skills/wtm-repo-setup/SKILL.md) |
| Automate a recurring flow, turn the conversation into an automation, or edit one | [skills/wtm-automation/SKILL.md](skills/wtm-automation/SKILL.md) |
"#;

const AUTOMATION_SKILL_GUIDE: &str = "\n\n## WorktreeManager automations\n\nBefore automating a recurring flow, turning a conversation into an automation or editing one, read [skills/wtm-automation/SKILL.md](skills/wtm-automation/SKILL.md).\n";

const HTML_PREVIEW_SKILL_GUIDE: &str = "\n\n## WorktreeManager chat\n\nWhen a chart, rich table, interactive view, or mockup would make a chat answer clearer, read and use [the HTML preview skill](skills/wtm-html-preview/SKILL.md) directly, even if the user did not request HTML.\n";

const HTML_PREVIEW_SKILL_ROW: &str = "| A chart, rich table, interactive view, or mockup would make a chat answer clearer | Read and use [the HTML preview skill](skills/wtm-html-preview/SKILL.md) directly, even if the user did not request HTML. |";

/// Text an earlier release installed, updated only while the vault still holds it verbatim.
struct SupersededText {
    previous: &'static str,
    current: &'static str,
}

const SUPERSEDED_GUIDE_TEXT: &[SupersededText] = &[
    SupersededText {
        previous: "\n\n## WorktreeManager chat\n\nWhen a static chart, rich table, or mockup would make a chat answer clearer, read and use [the HTML preview skill](skills/wtm-html-preview/SKILL.md) directly, even if the user did not request HTML.\n",
        current: HTML_PREVIEW_SKILL_GUIDE,
    },
    SupersededText {
        previous: "| A static chart, rich table, or mockup would make a chat answer clearer | Read and use [the HTML preview skill](skills/wtm-html-preview/SKILL.md) directly, even if the user did not request HTML. |",
        current: HTML_PREVIEW_SKILL_ROW,
    },
];

/// A support file version some release installed. A vault file that still matches one was
/// never edited, so it follows the current version. Editing a support file adds its new hash.
struct ReleasedSupportFile {
    rel_path: &'static str,
    sha256: &'static str,
}

const RELEASED_SUPPORT_FILES: &[ReleasedSupportFile] = &[
    ReleasedSupportFile {
        rel_path: "skills/task-log/SKILL.md",
        sha256: "ec56e1d41f15b2fe794176669c8eb67455cae6644145e2b01136332b8afdd00e",
    },
    ReleasedSupportFile {
        rel_path: "skills/task-log/SKILL.md",
        sha256: "c4ae0ac30afd929eac0a5ac21944b9b7621195f405ab88f57598d218059b8b28",
    },
    ReleasedSupportFile {
        rel_path: "scripts/new-task-note.sh",
        sha256: "8fc0361f5ce1d233c1f73599cb9e0974e169987cdfc333059f334cea8eb1c803",
    },
    ReleasedSupportFile {
        rel_path: "scripts/new-task-note.sh",
        sha256: "1915bee2f7b55fd28eba8fe2fd0eddca749de5a16b7816a2b8f7d58495344e12",
    },
    ReleasedSupportFile {
        rel_path: "scripts/archive-task-note.sh",
        sha256: "4490348bcb79da1ab81a35e4c789c21a0dcb69ffd777a3fea2e612564a63d9f7",
    },
    ReleasedSupportFile {
        rel_path: "scripts/archive-task-note.sh",
        sha256: "e2d4a0ab366c4765563d198dae1dfeb19c1f97852db3d5269c0b3c733a4a977a",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "3aca54b328ec34e23ec8c32f8c6219ee633bdd80f62310efcbb7293a676c37ea",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "abd57f97fbd5f7c10959f84ef14bc815e51d649f8a2c0d33b1f3013d23ffb5e8",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "7b7c1088928c80c33aa0a11652211474e5e07fbfd5d6f47f7b3bb6f840b8ee8a",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "6b2d19e8bbfc177699ac11b05d7fac74f1a9ee3040be7162625dba6199dec4e7",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "2a278247bb0989a1fe488d83a3c6222da725c43e873e487809bcb9644d39ade2",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "8b48192a4a009c3c1224d0f1a3ee1dbb5c45b2656d35bbca6bb1329b934542ac",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "adf5dccb83559f98d9ab3425f5b49bdbecc2c6fda6b24d04a4aaad67a773791b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "3fdabdde7c543e5564c9fbd03fd08a30ce400ab7e21061dce029ae7c029dc9cc",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "e6b338ce09e2783b0838181fb4414b1124fc5d6a4586033d159ff7dc71b8a389",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "7d3cafde7a5bbbd8cabcfd9a113ed404d8341e6c7626870183bcbf9e076a2088",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "80da9f3ae407451590d9c75baab28f7b5be37cc73216f99803cdd2656b1dc3e7",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm/SKILL.md",
        sha256: "12aaeea51a228d2deb5e29a228fdfd60b0249fcef1720c741becfc8409fcfd1b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-start-task/SKILL.md",
        sha256: "5383d48801a47bf203d60fd3b4de12a5052964482205191016a2a667864363cc",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-where-am-i/SKILL.md",
        sha256: "b9c4532c76c247a43c2b4c8cb7ab000175f64f42c0bb409b4a7dfb3a04d5641e",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-split-work/SKILL.md",
        sha256: "293caecb5371d4839580414a8bc605f39f0e4c40da01adea526eefd449de02a0",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-split-work/SKILL.md",
        sha256: "bd130fe3a00795bb2c1b632ddd8dc249185dcb1e876cf56ecc3c585d17da315b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-split-work/SKILL.md",
        sha256: "aa1f78b708e022020285c4d9c7f181f98700a856b24f454c1d420b5a247c0979",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-vault-project/SKILL.md",
        sha256: "dfffe0af32ffd71f5f6da05edf8b0a6ddcaa9bc37a99eef3562d85375a30f286",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-finish-task/SKILL.md",
        sha256: "5e3c061a1005be81abaa141e49ada3aa7fca750f4c1b84df220db34d73139e9b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-repo-setup/SKILL.md",
        sha256: "b6c19cb1e9a5d104223028d6c3b92d541eddaef4812e84240425de47e6c38c17",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-repo-setup/SKILL.md",
        sha256: "df88121069b119382f9fe5232ebff1f9b6dba1538547aa7f48d74ee302ec2391",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "09c36508ce31c61cb11324dff38309368a4b333944926fcd710e2fa35cd3ac83",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "744f217a0675ae9c18d49edadc7af80203c5d06e76fa57b1807ab9752762fe19",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "9ec8ccb5e9834b8285880589813d8d6ac02333756f1919f25854b71e74613f70",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "9863741a5c483097fd88720f4a411ec8f11f81629c38aaa920b111483fe3f5b2",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "f746cb46c803954018e0b1d1674468bb4980a2b61cd79d8e0d6a918789a4db5c",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/SKILL.md",
        sha256: "947176d9d0a86e48c9df31ffa8f348fb2bdab9a4f6e9e84beac4f31109f53fd5",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "9b67680259d5fc345b84ff1afd9258c4fc0f8352bf83f9b721df40b3e252b4bf",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "2fd0b8ffc26acc03734313ed2ceb41820b4543adc4ff05b078a45d2358fd7262",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "87e92ea81a852ee3467081da2eebd8782acf23c53e4d69eed86be0e8c45f4199",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "825b6345e9f3d56414edae605495796bca0669944f237a76cd43efa7d838fa84",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "309fa7ab51e039b398f1a1809b2dd3549b27afe8bd2ccd537b8703e529ae597a",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "bf268799889c4e8341eac6808eab97795a34dd33b20266548aa5d465121edf9b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "f33cf8428c0676f47375a7898efa36267701785d699dc9feb115335e15d02420",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "1f6805fe04d0f3bf085ac94ac820d822b3158e3ed614f971556e1ae22bbfc8ad",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "829b9dd42e8030a4e5e409d81af9f1752613386921ba037929c1b317af9f7b69",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "4ab0e3e7ea0b8e983c259ccb321b4f8b27721ddcd4a2ce974592f7862c51d6f0",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "720e87b710ba8581d9339caa257aa3cbbe5987ba3d2605aaf2ed69552e36c547",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "bbfa5150a01fcf55d54b318f6a75b45cf52bfb26a7ca1841a0bfe31bd18c4d13",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "4a4492d7b0f239391710bd25ea00e4584f906bfcbefd5e1319775b53bd978de9",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "bf9bf92f6a836c0bf5e6a14653f373d07fb3f1270590f4c37574c3aa3489aea4",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "34a72900634f3007e6362bd506725f01205778a940458b33ca983833c442c595",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "a2981252a4710cc89745beec6218ee7562c210b2a8715acac2d51be435b50ddd",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "dd1a7266b5943352423703c336e9ee5e2067f9b0f29ef4a6decc03a733cb6776",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/reference.md",
        sha256: "4bb4bc5182e8929bdf5f98ccae80762e2adeb1b9cd0ca9d81529295d45da2f3d",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/templates.md",
        sha256: "69d2821fa2644638e16c894ce90e675b4130e5c7f5c5de0abd40bfd1e7087d3b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/templates.md",
        sha256: "9b4963f7e3a02fa9720ffad11c073688c6424b0d95171ec683a16f14bdd6b27b",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-automation/templates.md",
        sha256: "25d4dccc2b07f603ecfe6114fc7b26729a91a67042168ce1aeee43e60829c55c",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-html-preview/SKILL.md",
        sha256: "dd4ee9142d5c4bb88d2068768eed511fc982f93d206be5b579aaae74dc46e08a",
    },
    ReleasedSupportFile {
        rel_path: "skills/wtm-html-preview/SKILL.md",
        sha256: "ccad02225dddd446891b969fecc0f9b2c24867eda5ef12f8f845162b4edf989f",
    },
];

const GUIDE_SECTIONS: &[GuideSection] = &[
    GuideSection {
        link: "[skills/task-log/SKILL.md](skills/task-log/SKILL.md)",
        text: TASK_NOTE_GUIDE,
    },
    GuideSection {
        link: "[skills/wtm/SKILL.md](skills/wtm/SKILL.md)",
        text: WTM_SKILLS_GUIDE,
    },
    GuideSection {
        link: "[skills/wtm-automation/SKILL.md](skills/wtm-automation/SKILL.md)",
        text: AUTOMATION_SKILL_GUIDE,
    },
    GuideSection {
        link: "](skills/wtm-html-preview/SKILL.md)",
        text: HTML_PREVIEW_SKILL_GUIDE,
    },
];

fn sha256_hex(contents: &str) -> String {
    format!("{:x}", Sha256::digest(contents.as_bytes()))
}

fn is_released_version(released: &[ReleasedSupportFile], rel_path: &str, contents: &str) -> bool {
    let sha256 = sha256_hex(contents);
    released
        .iter()
        .any(|released| released.rel_path == rel_path && released.sha256 == sha256)
}

fn update_unedited_support_file(
    path: &Path,
    file: &VaultFile,
    released: &[ReleasedSupportFile],
) -> Result<(), String> {
    let Ok(installed) = fs::read_to_string(path) else {
        return Ok(());
    };
    if installed == file.contents || !is_released_version(released, file.rel_path, &installed) {
        return Ok(());
    }
    UserFile::new(path)
        .unchanged_from(&installed)
        .replace(file.contents)
}

fn update_unedited_guide_text(guide: &str) -> String {
    SUPERSEDED_GUIDE_TEXT
        .iter()
        .fold(guide.to_string(), |guide, superseded| {
            guide.replace(superseded.previous, superseded.current)
        })
}

/// The startup repair and an explicit setup write the same files.
fn setup_guard() -> MutexGuard<'static, ()> {
    static SETUP: Mutex<()> = Mutex::new(());
    SETUP.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ensure_task_note_support(root: &Path) -> Result<(), String> {
    let _guard = setup_guard();
    write_task_note_support(root)
}

fn write_task_note_support(root: &Path) -> Result<(), String> {
    for file in SUPPORT_FILES {
        let path = root.join(file.rel_path);
        if path.exists() {
            update_unedited_support_file(&path, file, RELEASED_SUPPORT_FILES)?;
            continue;
        }
        fs::create_dir_all(path.parent().unwrap())
            .map_err(|e| format!("create vault support files: {e}"))?;
        UserFile::new(&path)
            .unchanged_from("")
            .replace(file.contents)?;
        if file.executable {
            crate::platform::set_mode(&path, 0o755)
                .map_err(|e| format!("chmod {}: {e}", path.display()))?;
        }
    }
    let agents = root.join("AGENTS.md");
    if agents.exists() {
        let contents = fs::read_to_string(&agents).map_err(|e| format!("read AGENTS.md: {e}"))?;
        let mut guided = update_unedited_guide_text(&contents);
        for section in GUIDE_SECTIONS {
            if !guided.contains(section.link) {
                guided.push_str(section.text);
            }
        }
        if guided != contents {
            UserFile::new(&agents)
                .unchanged_from(&contents)
                .replace(guided)?;
        }
    }
    Ok(())
}

/// Scaffold the vault structure at `root`. Idempotent: existing files are
/// preserved and missing ones created. Support files add skill references
/// to the guide without replacing user instructions.
pub(crate) fn scaffold_vault_at(root: &Path) -> Result<(), String> {
    let _guard = setup_guard();
    for dir in VAULT_DIRS {
        let path = root.join(dir);
        fs::create_dir_all(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
    }
    for file in VAULT_FILES {
        let path = root.join(file.rel_path);
        if path.exists() {
            continue;
        }
        UserFile::new(&path)
            .unchanged_from("")
            .replace(file.contents)?;
        if file.executable {
            crate::platform::set_mode(&path, 0o755)
                .map_err(|e| format!("chmod {}: {e}", path.display()))?;
        }
    }
    write_task_note_support(root)
}

/// Obsidian's registry of known vaults. Registering here is what makes
/// `obsidian://open?path=…` resolve without the user manually doing
/// "Open folder as vault" first.
#[cfg(not(windows))]
fn obsidian_config_path() -> Result<std::path::PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "HOME not set".to_string())?;
    Ok(Path::new(&home).join("Library/Application Support/obsidian/obsidian.json"))
}

/// On Windows Obsidian keeps its registry under the roaming application data folder.
#[cfg(windows)]
fn obsidian_config_path() -> Result<std::path::PathBuf, String> {
    let appdata = std::env::var("APPDATA").map_err(|_| "APPDATA not set".to_string())?;
    Ok(Path::new(&appdata).join("obsidian").join("obsidian.json"))
}

/// Add `vault_path` to Obsidian's vault registry if it isn't there yet.
/// Returns whether an entry was added. Creates the registry even when Obsidian
/// has never run, so enabling does not depend on a previous manual setup.
fn register_vault_at(config_path: &Path, vault_path: &str) -> Result<bool, String> {
    let _guard = setup_guard();
    let config_dir = config_path
        .parent()
        .ok_or("Missing Obsidian config directory")?;
    fs::create_dir_all(config_dir).map_err(|e| format!("create {}: {e}", config_dir.display()))?;

    let (original, mut config) = match fs::read_to_string(config_path) {
        Ok(raw) => {
            let config: serde_json::Value =
                serde_json::from_str(&raw).map_err(|e| format!("parse obsidian.json: {e}"))?;
            (raw, config)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (String::new(), serde_json::json!({}))
        }
        Err(e) => return Err(format!("read {}: {e}", config_path.display())),
    };

    let vaults = config
        .as_object_mut()
        .ok_or("obsidian.json is not an object")?
        .entry("vaults")
        .or_insert_with(|| serde_json::json!({}));
    let vaults = vaults.as_object_mut().ok_or("vaults is not an object")?;

    let normalized = vault_path.trim_end_matches('/');
    let already_registered = vaults.values().any(|v| {
        v.get("path")
            .and_then(|p| p.as_str())
            .map(|p| p.trim_end_matches('/'))
            == Some(normalized)
    });
    if already_registered {
        return Ok(false);
    }

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    // Obsidian uses 16 hex chars; derive them from the path + timestamp.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    (normalized, ts).hash(&mut hasher);
    let id = format!("{:016x}", hasher.finish());

    vaults.insert(id, serde_json::json!({ "path": normalized, "ts": ts }));
    let serialized =
        serde_json::to_string(&config).map_err(|e| format!("serialize obsidian.json: {e}"))?;
    UserFile::new(config_path)
        .unchanged_from(&original)
        .replace(serialized)?;
    Ok(true)
}

/// Whether the registry file already has an entry for `vault_path`. Read-only.
fn is_registered_at(config_path: &Path, vault_path: &str) -> bool {
    let Ok(raw) = fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let normalized = vault_path.trim_end_matches('/');
    config
        .get("vaults")
        .and_then(|v| v.as_object())
        .is_some_and(|vaults| {
            vaults.values().any(|v| {
                v.get("path")
                    .and_then(|p| p.as_str())
                    .map(|p| p.trim_end_matches('/'))
                    == Some(normalized)
            })
        })
}

#[cfg(not(windows))]
fn obsidian_running() -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", "Obsidian"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn obsidian_running() -> bool {
    let mut command = std::process::Command::new("tasklist");
    crate::platform::hide_console(&mut command)
        .args(["/FI", "IMAGENAME eq Obsidian.exe", "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("Obsidian.exe"))
        .unwrap_or(false)
}

/// Gracefully quit Obsidian and wait for it to exit (it flushes its registry
/// on quit). Returns whether it is actually gone.
fn quit_obsidian_and_wait() -> bool {
    // On Windows `taskkill` without `/F` asks the windows to close, like quitting from the menu.
    #[cfg(windows)]
    let _ = crate::platform::hide_console(&mut std::process::Command::new("taskkill"))
        .args(["/IM", "Obsidian.exe"])
        .output();
    #[cfg(not(windows))]
    let _ = std::process::Command::new("osascript")
        .args(["-e", "tell application \"Obsidian\" to quit"])
        .output();
    for _ in 0..20 {
        if !obsidian_running() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    false
}

/// Register the vault with Obsidian. Obsidian keeps its registry
/// in memory and rewrites the file on quit, so an entry written while it runs
/// is both invisible and clobbered — registration only counts with Obsidian
/// closed. `may_quit_obsidian` is set on the explicit enable flow, where
/// briefly closing Obsidian is acceptable; the startup self-heal instead skips
/// and converges on a later launch.
fn register_vault(vault_path: &str, may_quit_obsidian: bool) -> Result<(), String> {
    let config_path = obsidian_config_path()?;
    // An entry in the file almost always means Obsidian itself wrote it (our
    // writes only happen with Obsidian closed), so it is safe to trust.
    if is_registered_at(&config_path, vault_path) {
        return Ok(());
    }
    if obsidian_running() {
        if !may_quit_obsidian {
            return Ok(());
        }
        if !quit_obsidian_and_wait() {
            return Err(
                "Could not register the vault. Close Obsidian and try enabling again.".into(),
            );
        }
        // Obsidian rewrote the registry on quit; re-check against fresh contents.
        if is_registered_at(&config_path, vault_path) {
            return Ok(());
        }
    }
    register_vault_at(&config_path, vault_path)?;
    Ok(())
}

/// Full scaffold + Obsidian registration. Run on explicit enable: fills any
/// missing files and the task-note skill reference, and may briefly close Obsidian so the
/// registration sticks.
#[tauri::command(async)]
pub fn scaffold_vault(vault_path: String) -> Result<String, String> {
    let root = Path::new(&vault_path);
    scaffold_vault_at(root)?;
    register_vault(&vault_path, true)?;
    Ok(vault_path)
}

/// Startup self-heal for an enabled vault: recreate it only when the root
/// folder is missing entirely, repair support files and skills,
/// and keep the Obsidian registration current — without ever disturbing a
/// running Obsidian.
#[tauri::command(async)]
pub fn ensure_vault(vault_path: String) -> Result<String, String> {
    let root = Path::new(&vault_path);
    if !root.exists() {
        scaffold_vault_at(root)?;
    }
    ensure_task_note_support(root)?;
    register_vault(&vault_path, false)?;
    Ok(vault_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("wm-vault-test-{name}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fresh_scaffold_creates_dirs_and_files() {
        let parent = temp_dir("fresh");
        let root = parent.join("missing").join("vault");
        scaffold_vault_at(&root).unwrap();

        for dir in VAULT_DIRS {
            assert!(root.join(dir).is_dir(), "missing dir {dir}");
        }
        for file in VAULT_FILES {
            let path = root.join(file.rel_path);
            assert!(path.is_file(), "missing file {}", file.rel_path);
            let expected = if file.rel_path == "AGENTS.md" {
                format!("{}{TASK_NOTE_GUIDE}{WTM_SKILLS_GUIDE}", file.contents)
            } else {
                file.contents.to_string()
            };
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        }
        assert!(
            !root.join("_archive").exists(),
            "root _archive is created lazily by archive.sh"
        );

        fs::remove_dir_all(&parent).unwrap();
    }

    #[test]
    fn register_vault_preserves_invalid_registry_and_reports_error() {
        let dir = temp_dir("invalid-registry");
        let config = dir.join("obsidian.json");
        fs::write(&config, "invalid json").unwrap();
        assert!(register_vault_at(&config, "/some/vault").is_err());
        assert_eq!(fs::read_to_string(&config).unwrap(), "invalid json");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn register_vault_reports_unreadable_registry() {
        let dir = temp_dir("unreadable-registry");
        let config = dir.join("obsidian.json");
        fs::create_dir(&config).unwrap();
        let error = register_vault_at(&config, "/some/vault").unwrap_err();
        assert!(error.starts_with("read "), "{error}");
        assert!(config.is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scaffold_reports_when_target_is_a_file() {
        let dir = temp_dir("blocked-root");
        let root = dir.join("vault");
        fs::write(&root, "existing file").unwrap();
        assert!(scaffold_vault_at(&root).is_err());
        assert_eq!(fs::read_to_string(&root).unwrap(), "existing file");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scripts_are_executable() {
        let root = temp_dir("exec");
        scaffold_vault_at(&root).unwrap();

        for file in VAULT_FILES.iter().filter(|f| f.executable) {
            let mode = fs::metadata(root.join(file.rel_path))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755, "{} not 755", file.rel_path);
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ensure_vault_scaffolds_only_when_root_is_missing() {
        let root = temp_dir("ensure");
        scaffold_vault_at(&root).unwrap();
        fs::remove_file(root.join("templates/plan.md")).unwrap();

        // Root exists: nothing is recreated.
        assert!(!root.join("templates/plan.md").exists());
        if !root.exists() {
            scaffold_vault_at(&root).unwrap();
        }
        assert!(!root.join("templates/plan.md").exists());

        // Root gone: full scaffold comes back.
        fs::remove_dir_all(&root).unwrap();
        if !root.exists() {
            scaffold_vault_at(&root).unwrap();
        }
        assert!(root.join("templates/plan.md").is_file());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn register_vault_adds_an_entry_once() {
        let dir = temp_dir("obsidian");
        let config = dir.join("obsidian.json");
        fs::write(
            &config,
            r#"{"vaults":{"abc":{"path":"/existing/vault","ts":1,"open":true}}}"#,
        )
        .unwrap();

        assert!(register_vault_at(&config, "/new/vault").unwrap());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
        let vaults = parsed["vaults"].as_object().unwrap();
        assert_eq!(vaults.len(), 2);
        assert!(vaults
            .values()
            .any(|v| v["path"].as_str() == Some("/new/vault")));
        // The pre-existing entry is untouched.
        assert_eq!(
            parsed["vaults"]["abc"]["path"].as_str(),
            Some("/existing/vault")
        );

        // Idempotent, including with a trailing slash.
        assert!(!register_vault_at(&config, "/new/vault").unwrap());
        assert!(!register_vault_at(&config, "/new/vault/").unwrap());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn register_vault_creates_registry_when_obsidian_never_ran() {
        let dir = temp_dir("no-obsidian");
        let config = dir.join("missing-dir").join("obsidian.json");
        assert!(register_vault_at(&config, "/some/vault").unwrap());
        assert!(is_registered_at(&config, "/some/vault"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn register_vault_creates_config_when_dir_exists() {
        let dir = temp_dir("fresh-obsidian");
        let config = dir.join("obsidian.json");
        assert!(register_vault_at(&config, "/some/vault").unwrap());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(parsed["vaults"].as_object().unwrap().len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rescaffold_preserves_edits_and_restores_deletions() {
        let root = temp_dir("idempotent");
        scaffold_vault_at(&root).unwrap();

        let agents = root.join("AGENTS.md");
        fs::write(&agents, "user-edited contents").unwrap();
        fs::remove_file(root.join("templates/plan.md")).unwrap();

        scaffold_vault_at(&root).unwrap();

        assert_eq!(
            fs::read_to_string(&agents).unwrap(),
            format!(
                "user-edited contents{TASK_NOTE_GUIDE}{WTM_SKILLS_GUIDE}{HTML_PREVIEW_SKILL_GUIDE}"
            )
        );
        assert_eq!(
            fs::read_to_string(root.join("templates/plan.md")).unwrap(),
            TEMPLATE_PLAN,
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn task_note_upgrade_is_additive_and_idempotent() {
        let root = temp_dir("task-note-upgrade");
        fs::write(root.join("AGENTS.md"), "User instructions\n").unwrap();
        fs::create_dir_all(root.join("task-logs/_archive")).unwrap();
        fs::write(root.join("task-logs/legacy.md"), "legacy note").unwrap();
        fs::write(root.join("task-logs/_archive/old.md"), "archived history").unwrap();
        ensure_task_note_support(&root).unwrap();
        for file in SUPPORT_FILES {
            assert_eq!(
                fs::read_to_string(root.join(file.rel_path)).unwrap(),
                file.contents
            );
            if file.executable {
                assert_eq!(
                    fs::metadata(root.join(file.rel_path))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o755
                );
            }
        }
        let instructions = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert!(instructions.starts_with("User instructions\n"));
        fs::write(root.join("scripts/new-task-note.sh"), "user script").unwrap();
        ensure_task_note_support(&root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            instructions
        );
        assert_eq!(
            fs::read_to_string(root.join("scripts/new-task-note.sh")).unwrap(),
            "user script"
        );
        assert_eq!(
            fs::read_to_string(root.join("task-logs/legacy.md")).unwrap(),
            "legacy note"
        );
        assert_eq!(
            fs::read_to_string(root.join("task-logs/_archive/old.md")).unwrap(),
            "archived history"
        );
        assert!(!root.join("templates/plan.md").exists());
        fs::remove_file(root.join("AGENTS.md")).unwrap();
        ensure_task_note_support(&root).unwrap();
        assert!(!root.join("AGENTS.md").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skills_upgrade_appends_only_the_missing_guide_section() {
        let root = temp_dir("skills-upgrade");
        let existing = format!("User instructions\n{TASK_NOTE_GUIDE}");
        fs::write(root.join("AGENTS.md"), &existing).unwrap();
        fs::create_dir_all(root.join("skills/wtm")).unwrap();
        fs::write(root.join("skills/wtm/SKILL.md"), "user skill").unwrap();

        ensure_task_note_support(&root).unwrap();
        ensure_task_note_support(&root).unwrap();

        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            format!("{existing}{WTM_SKILLS_GUIDE}{HTML_PREVIEW_SKILL_GUIDE}")
        );
        assert_eq!(
            fs::read_to_string(root.join("skills/wtm/SKILL.md")).unwrap(),
            "user skill"
        );
        assert!(root.join("skills/wtm-start-task/SKILL.md").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skills_upgrade_adds_the_automation_skill_to_an_older_guide() {
        let root = temp_dir("automation-upgrade");
        let automation_link = GUIDE_SECTIONS[2].link;
        let older_guide: String = WTM_SKILLS_GUIDE
            .lines()
            .filter(|line| !line.contains(automation_link))
            .map(|line| format!("{line}\n"))
            .collect();
        let existing = format!("User instructions\n{TASK_NOTE_GUIDE}{older_guide}");
        fs::write(root.join("AGENTS.md"), &existing).unwrap();

        ensure_task_note_support(&root).unwrap();
        ensure_task_note_support(&root).unwrap();

        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            format!("{existing}{AUTOMATION_SKILL_GUIDE}{HTML_PREVIEW_SKILL_GUIDE}")
        );
        assert!(root.join("skills/wtm-automation/reference.md").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skills_upgrade_adds_html_preview_to_an_existing_guide_once() {
        let root = temp_dir("html-preview-upgrade");
        let agents = root.join("AGENTS.md");
        let skill = root.join("skills/wtm-html-preview/SKILL.md");
        let existing = format!("User instructions\n{TASK_NOTE_GUIDE}{WTM_SKILLS_GUIDE}");
        fs::write(&agents, &existing).unwrap();

        ensure_task_note_support(&root).unwrap();
        assert!(skill.is_file());
        fs::write(&skill, "user skill").unwrap();
        ensure_task_note_support(&root).unwrap();

        assert_eq!(
            fs::read_to_string(agents).unwrap(),
            format!("{existing}{HTML_PREVIEW_SKILL_GUIDE}")
        );
        assert_eq!(fs::read_to_string(skill).unwrap(), "user skill");
        fs::remove_dir_all(root).unwrap();
    }

    fn support_file(rel_path: &str) -> &'static VaultFile {
        SUPPORT_FILES
            .iter()
            .find(|file| file.rel_path == rel_path)
            .unwrap()
    }

    const OLD_REFERENCE: &str = "# Old automation reference\n";

    fn released_old_reference() -> [ReleasedSupportFile; 1] {
        [ReleasedSupportFile {
            rel_path: "skills/wtm-automation/reference.md",
            sha256: Box::leak(sha256_hex(OLD_REFERENCE).into_boxed_str()),
        }]
    }

    fn installed_reference(name: &str, contents: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = temp_dir(name);
        let reference = root.join("skills/wtm-automation/reference.md");
        fs::create_dir_all(reference.parent().unwrap()).unwrap();
        fs::write(&reference, contents).unwrap();
        (root, reference)
    }

    #[test]
    fn every_support_file_version_is_registered_as_released() {
        for file in SUPPORT_FILES {
            assert!(
                is_released_version(RELEASED_SUPPORT_FILES, file.rel_path, file.contents),
                "add the sha256 of {} to RELEASED_SUPPORT_FILES",
                file.rel_path
            );
        }
    }

    #[test]
    fn upgrade_updates_an_unedited_released_support_file_once() {
        let (root, reference) = installed_reference("support-file-unedited", OLD_REFERENCE);
        let file = support_file("skills/wtm-automation/reference.md");

        update_unedited_support_file(&reference, file, &released_old_reference()).unwrap();
        update_unedited_support_file(&reference, file, &released_old_reference()).unwrap();

        assert_eq!(fs::read_to_string(reference).unwrap(), file.contents);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_keeps_an_edited_support_file() {
        let edited = format!("{OLD_REFERENCE}Prefer tables.\n");
        let (root, reference) = installed_reference("support-file-edited", &edited);
        let file = support_file("skills/wtm-automation/reference.md");

        update_unedited_support_file(&reference, file, &released_old_reference()).unwrap();

        assert_eq!(fs::read_to_string(reference).unwrap(), edited);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_ignores_a_released_version_of_another_support_file() {
        let (root, skill) = installed_reference("support-file-other-path", OLD_REFERENCE);
        let file = support_file("skills/wtm-automation/SKILL.md");

        update_unedited_support_file(&skill, file, &released_old_reference()).unwrap();

        assert_eq!(fs::read_to_string(skill).unwrap(), OLD_REFERENCE);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_skips_an_unreadable_support_file() {
        let root = temp_dir("support-file-unreadable");
        let reference = root.join("skills/wtm-automation/reference.md");
        fs::create_dir_all(&reference).unwrap();

        update_unedited_support_file(
            &reference,
            support_file("skills/wtm-automation/reference.md"),
            &released_old_reference(),
        )
        .unwrap();

        assert!(reference.is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_updates_the_unedited_appended_html_preview_section_once() {
        let root = temp_dir("html-preview-section-unedited");
        let agents = root.join("AGENTS.md");
        let user_instructions = format!("User instructions\n{TASK_NOTE_GUIDE}{WTM_SKILLS_GUIDE}");
        fs::write(
            &agents,
            format!("{user_instructions}{}", SUPERSEDED_GUIDE_TEXT[0].previous),
        )
        .unwrap();

        ensure_task_note_support(&root).unwrap();
        ensure_task_note_support(&root).unwrap();

        assert_eq!(
            fs::read_to_string(agents).unwrap(),
            format!("{user_instructions}{HTML_PREVIEW_SKILL_GUIDE}")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_updates_the_unedited_html_preview_row_of_a_scaffolded_guide() {
        let root = temp_dir("html-preview-row-unedited");
        let agents = root.join("AGENTS.md");
        scaffold_vault_at(&root).unwrap();
        let current = fs::read_to_string(&agents).unwrap();
        let scaffolded = current.replace(HTML_PREVIEW_SKILL_ROW, SUPERSEDED_GUIDE_TEXT[1].previous);
        assert_ne!(scaffolded, current);
        fs::write(&agents, scaffolded).unwrap();

        ensure_task_note_support(&root).unwrap();

        assert_eq!(fs::read_to_string(agents).unwrap(), current);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_keeps_an_edited_html_preview_section() {
        let root = temp_dir("html-preview-section-edited");
        let agents = root.join("AGENTS.md");
        let edited = SUPERSEDED_GUIDE_TEXT[0]
            .previous
            .replace("static chart", "static SVG chart");
        let existing = format!("User instructions\n{TASK_NOTE_GUIDE}{WTM_SKILLS_GUIDE}{edited}");
        fs::write(&agents, &existing).unwrap();

        ensure_task_note_support(&root).unwrap();

        assert_eq!(fs::read_to_string(agents).unwrap(), existing);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guide_links_every_installed_skill() {
        for file in SUPPORT_FILES
            .iter()
            .filter(|file| file.rel_path.ends_with("/SKILL.md"))
        {
            let link = format!("]({})", file.rel_path);
            assert!(
                AGENTS_MD.contains(&link) || WTM_SKILLS_GUIDE.contains(&link),
                "{} missing from the guide",
                file.rel_path
            );
        }
    }
}
