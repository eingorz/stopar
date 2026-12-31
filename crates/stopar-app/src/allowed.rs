//! Which scripts the user has allowed to run. A permission belongs to the exact text, so any change of a script
//! from somebody else asks again.

use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

/// Far more than anybody allows by hand.
const MAX_FILE: u64 = 4 << 20;

#[derive(Default)]
pub(crate) struct Allowed {
    marks: HashSet<String>,
    /// Those that are in the file.
    kept: HashSet<String>,
    file: Option<PathBuf>,
}

fn mark(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

impl Allowed {
    pub fn load(file: Option<PathBuf>) -> Self {
        let small = file.as_ref().filter(|f| fs::metadata(f).is_ok_and(|m| m.len() <= MAX_FILE));
        let text = small.and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default();
        let valid = |line: &&str| line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit());
        let marks: HashSet<String> = text.lines().filter(valid).map(str::to_owned).collect();
        Self { kept: marks.clone(), marks, file }
    }

    pub fn has(&self, text: &str) -> bool {
        self.marks.contains(&mark(text))
    }

    /// `remember` also keeps the permission for the next run of Stopar.
    pub fn add(&mut self, text: &str, remember: bool) {
        let mark = mark(text);
        self.marks.insert(mark.clone());
        if let Some(file) = self.file.as_ref().filter(|_| remember)
            && self.kept.insert(mark.clone())
        {
            // Without the file, Stopar only asks again.
            let _ = file.parent().map(fs::create_dir_all);
            let open = OpenOptions::new().create(true).append(true).mode(0o600).open(file);
            let _ = open.and_then(|mut f| writeln!(f, "{mark}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_is_for_the_exact_text() {
        let file = stopar_testprogs::run::dir().join("allowed/scripts");
        let mut allowed = Allowed::load(Some(file.clone()));
        allowed.add("nop", true);
        allowed.add("ret", false);
        allowed.add("int3", false);
        allowed.add("int3", true);
        assert!(allowed.has("nop") && allowed.has("ret") && !allowed.has("nop "));
        let again = Allowed::load(Some(file.clone()));
        assert!(again.has("nop") && again.has("int3") && !again.has("ret"));
        fs::write(&file, "damaged\n\u{0}").unwrap();
        assert!(!Allowed::load(Some(file)).has("nop"));
    }
}
