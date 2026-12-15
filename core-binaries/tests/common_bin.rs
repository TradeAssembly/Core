use std::path::PathBuf;
use std::sync::OnceLock;

#[allow(dead_code)]
static ROLE_DIR: OnceLock<PathBuf> = OnceLock::new();

#[allow(dead_code)]
pub fn role_binary(name: &str) -> PathBuf {
    let dir = ROLE_DIR.get_or_init(|| {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_tradeassembly"));
        let parent = exe.parent().expect("binary parent directory");
        let role_dir = parent.join("multi-call-roles");
        std::fs::create_dir_all(&role_dir).expect("create multi-call-roles dir");
        for role in [
            "tradeassembly",
            "tradeassembly-core-runner",
            "tradeassembly-connected-runner",
            "tradeassembly-reach-node",
        ] {
            let file_name = if cfg!(windows) {
                format!("{role}.exe")
            } else {
                role.to_string()
            };
            let target = role_dir.join(file_name);
            if !target.exists() && std::fs::hard_link(&exe, &target).is_err() {
                #[cfg(unix)]
                std::os::unix::fs::symlink(&exe, &target).expect("symlink role binary");
                #[cfg(not(unix))]
                std::fs::copy(&exe, &target).expect("copy role binary");
            }
        }
        role_dir
    });
    let file_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    dir.join(file_name)
}
