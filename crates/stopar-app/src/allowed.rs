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
    /// Written by the user, or allowed for good. The others count only until Stopar ends.
    lasting: HashSet<String>,
    file: Option<PathBuf>,
}

fn mark(text: &str) -> String {
    hex(Sha256::digest(text.as_bytes()).as_slice())
}

/// For Lua of a table with exactly this content. It never equals the mark of a script.
pub(crate) fn mark_of_table(source: &[u8]) -> String {
    hex(Sha256::new().chain_update(b"Lua of a table\0").chain_update(source).finalize().as_slice())
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Allowed {
    pub fn load(file: Option<PathBuf>) -> Self {
        let small = file.as_ref().filter(|f| fs::metadata(f).is_ok_and(|m| m.len() <= MAX_FILE));
        let text = small.and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default();
        let valid = |line: &&str| line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit());
        let marks: HashSet<String> = text.lines().filter(valid).map(str::to_owned).collect();
        Self { kept: marks.clone(), lasting: marks.clone(), marks, file }
    }

    pub fn has(&self, text: &str) -> bool {
        self.marks.contains(&mark(text))
    }

    /// A script the user wrote. It gets into the file only once it is used, see [`used`](Self::used).
    pub fn own(&mut self, text: &str) {
        let mark = mark(text);
        self.lasting.insert(mark.clone());
        self.marks.insert(mark);
    }

    /// Whether the permission is not only for this run of Stopar.
    pub fn lasts(&self, text: &str) -> bool {
        self.lasting.contains(&mark(text))
    }

    /// The script was turned on. One that was allowed only for this run will ask again in the next one.
    pub fn used(&mut self, text: &str) {
        if self.lasts(text) {
            self.add(text, true);
        }
    }

    /// Whether Lua of a table was allowed for good.
    pub fn has_mark(&self, mark: &str) -> bool {
        self.lasting.contains(mark)
    }

    /// `remember` also keeps the permission for the next run of Stopar.
    pub fn add(&mut self, text: &str, remember: bool) {
        self.add_mark(mark(text), remember);
    }

    pub fn add_mark(&mut self, mark: String, remember: bool) {
        self.marks.insert(mark.clone());
        if remember {
            self.lasting.insert(mark.clone());
        }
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
        // Turning them on changes nothing about that, only what the user wrote is kept.
        allowed.own("hlt");
        assert!(allowed.has("hlt") && !Allowed::load(Some(file.clone())).has("hlt"));
        ["ret", "hlt"].iter().for_each(|text| allowed.used(text));
        let again = Allowed::load(Some(file.clone()));
        assert!(again.has("hlt"));
        assert!(again.has("nop") && again.has("int3") && !again.has("ret"));
        fs::write(&file, "damaged\n\u{0}").unwrap();
        assert!(!Allowed::load(Some(file)).has("nop"));
    }
}
