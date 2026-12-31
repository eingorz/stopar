//! Searches for patterns that scripts ask for. They take long, so they run outside of the session.

use crate::{Error, script::View};
use stopar_asm::{Area, pattern};
use stopar_target::Mapping;

/// Which memory is searched: `+W-X` has to be writable and must not run, `*` or nothing does not matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Protection {
    write: Option<bool>,
    exec: Option<bool>,
}

impl Protection {
    fn parse(text: &str) -> Result<Self, String> {
        let mut out = Self::default();
        let mut wanted = Some(true);
        for c in text.chars().filter(|c| !c.is_whitespace()) {
            match c.to_ascii_uppercase() {
                '+' => wanted = Some(true),
                '-' => wanted = Some(false),
                '*' => wanted = None,
                'W' => out.write = wanted,
                'X' => out.exec = wanted,
                // Windows marks memory that is copied when it is written; Linux does not tell.
                'C' => {}
                _ => return Err(format!("\"{text}\" is no protection of memory")),
            }
        }
        Ok(out)
    }

    fn fits(self, m: &Mapping) -> bool {
        self.write.is_none_or(|w| w == m.write) && self.exec.is_none_or(|x| x == m.exec)
    }
}

/// Where a place may lie.
enum Align {
    Any,
    Multiple(u64),
    /// The last digits.
    Ends(String),
}

pub(crate) struct Search {
    pub view: View,
    pub pattern: String,
    pub module: Option<String>,
    pub protection: String,
    pub align: Option<(u8, String)>,
    pub most: usize,
}

impl Search {
    /// Places of the pattern, sorted.
    pub fn run(mut self) -> Result<Vec<u64>, Error> {
        let refused = |why: String| Error::Lua(why);
        let pattern = pattern(&self.pattern).map_err(refused)?;
        let protection = Protection::parse(&self.protection).map_err(refused)?;
        let bad = |param: &str| refused(format!("\"{param}\" is no alignment"));
        let align = match &self.align {
            None | Some((0, _)) => Align::Any,
            Some((1, param)) => match u64::from_str_radix(param.trim(), 16) {
                Ok(step) if step > 0 => Align::Multiple(step),
                _ => return Err(bad(param)),
            },
            Some((2, param)) if param.trim().chars().all(|c| c.is_ascii_hexdigit()) => {
                Align::Ends(param.trim().to_ascii_uppercase())
            }
            Some((_, param)) => return Err(bad(param)),
        };
        let maps = self.view.maps.iter().filter(|m| protection.fits(m)).cloned().collect();
        self.view.maps = std::sync::Arc::new(maps);
        let area = self.module.map_or(Area::Everywhere, Area::Module);
        let fits = |addr: &u64| match &align {
            Align::Any => true,
            Align::Multiple(step) => addr.is_multiple_of(*step),
            Align::Ends(digits) => format!("{addr:016X}").ends_with(digits),
        };
        // With an alignment, places that do not fit must not take the room of those that do.
        let most = if matches!(align, Align::Any) { self.most } else { crate::script::MANY };
        let mut found = self.view.find(&area, &pattern, most).map_err(refused)?;
        found.retain(fits);
        found.truncate(self.most);
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protection_of_memory() {
        let parse = |text| Protection::parse(text).unwrap();
        assert_eq!(parse("+W-C"), Protection { write: Some(true), exec: None });
        assert_eq!(parse("+X-C-W"), Protection { write: Some(false), exec: Some(true) });
        assert_eq!(parse("*X*C*W"), Protection::default());
        assert!(Protection::parse("rwx?").is_err());
    }
}
