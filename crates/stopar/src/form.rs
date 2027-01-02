//! What the user can choose in the scan form, and how it becomes a command.

use std::time::Duration;
use stopar_app::{
    Command, Rule, Selection, Settings, ValueKind,
    core::{Compare, Encoding, FloatMatch, InputError, Kind, Relation, ValueType},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Value,
    Snapshots,
    Bytes,
}

pub const MODES: [(Mode, &str); 3] = [(Mode::Value, "Value"), (Mode::Snapshots, "Snapshots"), (Mode::Bytes, "Bytes")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Exact,
    Bigger,
    Smaller,
    Between,
    Unknown,
    Increased,
    Decreased,
    IncreasedBy,
    DecreasedBy,
    Changed,
    Unchanged,
    UnchangedFor,
}

const WATCH: Duration = Duration::from_secs(5);

impl How {
    pub fn all(first: bool, mode: Mode) -> &'static [How] {
        use How::*;
        match (mode, first) {
            (Mode::Bytes, true) => &[Exact],
            (Mode::Bytes, false) => &[Exact, Changed, Unchanged],
            (_, true) => &[Exact, Bigger, Smaller, Between, Unknown],
            (_, false) => &[
                Exact,
                Bigger,
                Smaller,
                Between,
                Increased,
                Decreased,
                IncreasedBy,
                DecreasedBy,
                Changed,
                Unchanged,
                UnchangedFor,
            ],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            How::Exact => "Exact value",
            How::Bigger => "Bigger than",
            How::Smaller => "Smaller than",
            How::Between => "Between",
            How::Unknown => "Unknown value",
            How::Increased => "Increased",
            How::Decreased => "Decreased",
            How::IncreasedBy => "Increased by",
            How::DecreasedBy => "Decreased by",
            How::Changed => "Changed",
            How::Unchanged => "Unchanged",
            How::UnchangedFor => "Unchanged 5 s",
        }
    }

    /// How many values it needs.
    pub fn values(self) -> usize {
        match self {
            How::Between => 2,
            How::Exact | How::Bigger | How::Smaller | How::IncreasedBy | How::DecreasedBy => 1,
            _ => 0,
        }
    }

    pub fn compare(self, value: &str, upto: &str) -> Compare {
        let value = value.to_owned();
        match self {
            How::Exact => Compare::Exact(value),
            How::Bigger => Compare::Bigger(value),
            How::Smaller => Compare::Smaller(value),
            How::Between => Compare::Between(value, upto.to_owned()),
            How::Unknown => Compare::Unknown,
            How::Increased => Compare::Increased,
            How::Decreased => Compare::Decreased,
            How::IncreasedBy => Compare::IncreasedBy(value),
            How::DecreasedBy => Compare::DecreasedBy(value),
            How::Changed => Compare::Changed,
            How::Unchanged => Compare::Unchanged,
            How::UnchangedFor => Compare::UnchangedFor(WATCH),
        }
    }
}

/// Types for the first and the second tab; the names are also what settings remember.
pub const NUMBERS: [&str; 7] = ["4 Bytes", "Float", "Double", "Byte", "2 Bytes", "8 Bytes", "All"];
pub const PATTERNS: [&str; 4] = ["Array of bytes", "Text", "Text, any case", "Text UTF-16"];
pub const RELATIONS: [(Relation, &str); 3] = [
    (Relation::Different, "Same in group, different after"),
    (Relation::Lower, "Same in group, lower after"),
    (Relation::Higher, "Same in group, higher after"),
];

pub fn value_type(name: &str) -> ValueType {
    let text = |encoding, ignore_case| ValueType::Text { encoding, ignore_case };
    match name {
        "All" => ValueType::All,
        "Array of bytes" => ValueType::Bytes,
        "Text" => text(Encoding::Utf8, false),
        "Text, any case" => text(Encoding::Utf8, true),
        "Text UTF-16" => text(Encoding::Utf16, false),
        name => ValueType::Number(kind(name).unwrap_or(Kind::Bytes4)),
    }
}

/// The name of a type that is searched for, whoever began the search.
pub fn type_label(value_type: ValueType) -> Option<&'static str> {
    NUMBERS.into_iter().chain(PATTERNS).find(|name| self::value_type(name) == value_type)
}

/// What the field with the type shows: that of the running search, which cannot be changed, and otherwise the choice of
/// the user. Snapshots are always compared as the chosen type.
pub fn shown_type(mode: Mode, running: Option<ValueType>) -> Option<&'static str> {
    running.filter(|_| mode != Mode::Snapshots).and_then(type_label)
}

pub fn kind(name: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| k.to_string() == name)
}

/// The type to search for to find a value of the table again.
pub fn type_of(kind: ValueKind) -> ValueType {
    match kind {
        ValueKind::Number(kind) => ValueType::Number(kind),
        ValueKind::Text { wide, .. } => {
            let encoding = if wide { Encoding::Utf16 } else { Encoding::Utf8 };
            ValueType::Text { encoding, ignore_case: false }
        }
        ValueKind::Bytes(_) => ValueType::Bytes,
        ValueKind::Bits { .. } => ValueType::Number(Kind::Byte),
    }
}

pub fn selection(settings: &Settings) -> Selection {
    let only = |on: bool| if on { Rule::Only } else { Rule::Any };
    Selection {
        writable: only(settings.scan.writable),
        executable: only(settings.scan.executable),
        ..Default::default()
    }
}

/// `None` lets the alignment follow from the type.
pub fn step(settings: &Settings) -> Option<usize> {
    (!settings.scan.aligned).then_some(1)
}

pub fn scan(
    first: bool,
    how: How,
    type_name: &str,
    value: &str,
    upto: &str,
    settings: &Settings,
) -> Result<Command, InputError> {
    if how.values() > 0 && value.trim().is_empty() || how.values() > 1 && upto.trim().is_empty() {
        return Err(InputError::Empty);
    }
    let compare = how.compare(value, upto);
    let float_match = FloatMatch::Rounded;
    Ok(if first {
        let (value_type, step, selection) = (value_type(type_name), step(settings), selection(settings));
        Command::FirstScan { value_type, compare, float_match, step, selection }
    } else {
        Command::NextScan { compare, float_match }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_is_that_of_the_running_search() {
        for name in NUMBERS.into_iter().chain(PATTERNS) {
            assert_eq!(type_label(value_type(name)), Some(name));
        }
        let running = Some(ValueType::Number(Kind::Bytes4));
        assert_eq!(shown_type(Mode::Value, running), Some("4 Bytes"));
        assert_eq!(shown_type(Mode::Value, Some(ValueType::Bytes)), Some("Array of bytes"));
        // Without one, and for snapshots, the user chooses.
        assert_eq!((shown_type(Mode::Value, None), shown_type(Mode::Snapshots, running)), (None, None));
    }

    #[test]
    fn the_form_becomes_a_command() {
        let mut settings = Settings::default();
        settings.scan.aligned = false;
        settings.scan.writable = false;
        let command = scan(true, How::Between, "Float", "1", "2", &settings).unwrap();
        let Command::FirstScan { value_type, compare, step, selection, .. } = command else { panic!() };
        assert_eq!((value_type, step), (ValueType::Number(Kind::Float), Some(1)));
        assert_eq!(compare, Compare::Between("1".into(), "2".into()));
        assert_eq!((selection.writable, selection.executable), (Rule::Any, Rule::Any));
        assert_eq!(scan(true, How::Between, "Float", "1", " ", &settings).unwrap_err(), InputError::Empty);
        // An address goes to the scan as it is typed.
        let command = scan(true, How::Exact, "4 Bytes", "0x1EB46FB4", "", &settings).unwrap();
        assert!(matches!(command, Command::FirstScan { compare: Compare::Exact(v), .. } if v == "0x1EB46FB4"));
        assert!(scan(false, How::Changed, "Float", "", "", &settings).is_ok());
        assert!(NUMBERS.iter().filter(|n| **n != "All").all(|n| kind(n).is_some()));
        assert!(!How::all(true, Mode::Value).contains(&How::Changed));
    }
}
