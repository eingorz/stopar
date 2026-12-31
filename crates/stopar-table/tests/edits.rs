//! Edits of a table: what changes, and that nothing else does.

use std::{fs, os::unix::fs::PermissionsExt};
use stopar_core::Kind;
use stopar_table::{EntryKind, Error, Fields, Key, Table, ValueKind, read, write};
use stopar_testprogs::run;

const TABLE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<CheatTable CheatEngineTableVersion="45">
  <CheatEntries>
    <CheatEntry>
      <ID>7</ID>
      <Description>"Player"</Description>
      <Options moHideChildren="1"/>
      <LastState Value="" RealAddress="00000000"/>
      <GroupHeader>1</GroupHeader>
      <CheatEntries>
        <CheatEntry>
          <ID>8</ID>
          <Description>"Health &amp; armor"</Description>
          <!-- kept -->
          <ShowAsSigned>0</ShowAsSigned>
          <VariableType>Float</VariableType>
          <Address>"game.exe"+6A1B240</Address>
          <Offsets>
            <Offset>1A0</Offset>
            <Offset>38</Offset>
          </Offsets>
          <Hotkeys><Hotkey><Action>Toggle Activation</Action></Hotkey></Hotkeys>
        </CheatEntry>
      </CheatEntries>
    </CheatEntry>
    <CheatEntry>
      <ID>9</ID>
      <Description>No quotes</Description>
      <VariableType>Auto Assembler Script</VariableType>
      <AssemblerScript>[ENABLE]
{$lua}
[DISABLE]</AssemblerScript>
    </CheatEntry>
    <CheatEntry>
      <ID>10</ID>
      <Description>"Name"</Description>
      <VariableType>String</VariableType>
      <Length>16</Length>
      <Unicode>1</Unicode>
      <Address>1F00</Address>
    </CheatEntry>
  </CheatEntries>
  <LuaScript>print("hi")</LuaScript>
  <UserdefinedSymbols/>
</CheatTable>
"#;

fn table(source: &str) -> Table {
    Table::parse(source.as_bytes().to_vec()).unwrap()
}

fn text(table: &Table) -> String {
    String::from_utf8(table.source().to_vec()).unwrap()
}

fn key(table: &Table, description: &str) -> Key {
    table.entries().iter().find(|e| e.description == description).unwrap().key
}

fn fields(table: &Table, key: Key) -> Fields {
    let e = table.entry(key).unwrap();
    let EntryKind::Value(kind) = e.kind else { panic!("not a value") };
    Fields { description: e.description.clone(), address: e.address.clone(), offsets: e.offsets.clone(), kind }
}

fn health() -> Fields {
    Fields {
        description: "Ammo".into(),
        address: "game.exe+10".into(),
        offsets: vec![],
        kind: ValueKind::Number(Kind::Bytes4),
    }
}

#[test]
fn reads_entries() {
    let t = table(TABLE);
    let all: Vec<_> = t.entries().iter().map(|e| (e.depth, e.parent, e.description.as_str())).collect();
    assert_eq!(all, [(0, None, "Player"), (1, Some(0), "Health & armor"), (0, None, "No quotes"), (0, None, "Name")]);
    let [player, health, script, name] = t.entries() else { panic!() };
    assert_eq!((&player.kind, player.hides_children), (&EntryKind::Group, true));
    assert_eq!(health.kind, EntryKind::Value(ValueKind::Number(Kind::Float)));
    assert_eq!(
        (health.address.as_str(), &health.offsets[..]),
        ("\"game.exe\"+6A1B240", &["1A0".to_owned(), "38".into()][..])
    );
    assert_eq!(health.style.signed, Some(false));
    assert_eq!(script.kind, EntryKind::Script { lua: true });
    assert_eq!(name.kind, EntryKind::Value(ValueKind::Text { len: 16, wide: true }));
    assert!(t.has_lua() && !t.has_forms());
    assert_eq!(t.source(), TABLE.as_bytes());
}

#[test]
fn an_edit_replaces_only_the_value() {
    let mut t = table(TABLE);
    let health = key(&t, "Health & armor");
    let mut f = fields(&t, health);
    t.edit(health, &f).unwrap();
    assert_eq!(text(&t), TABLE, "the same values change nothing");
    f.description = "Život <1>".into();
    f.kind = ValueKind::Number(Kind::Double);
    t.edit(health, &f).unwrap();
    let expected =
        TABLE.replace("Health &amp; armor", "Život &lt;1&gt;").replace("<VariableType>Float<", "<VariableType>Double<");
    assert_eq!(text(&t), expected);
    assert_eq!(fields(&t, health), f, "the key still leads to the entry");
    f.address = "game.exe+20".into();
    f.offsets = vec!["8".into()];
    t.edit(health, &f).unwrap();
    assert!(text(&t).contains(
        "<Address>game.exe+20</Address>\n          <Offsets>\n            <Offset>8</Offset>\n          </Offsets>\n          <Hotkeys>"
    ));
    f.offsets.clear();
    t.edit(health, &f).unwrap();
    assert!(text(&t).contains("<Address>game.exe+20</Address>\n          <Hotkeys>"));
}

#[test]
fn missing_elements_are_added_in_place() {
    let mut t = table(TABLE);
    let name = key(&t, "Name");
    let mut f = fields(&t, name);
    f.kind = ValueKind::Bytes(4);
    f.offsets = vec!["10".into(), "-8".into()];
    t.edit(name, &f).unwrap();
    assert_eq!(fields(&t, name), f);
    let expected = "<VariableType>Array of byte</VariableType>\n      <Length>16</Length>\n      <Unicode>1</Unicode>\n      \
                    <Address>1F00</Address>\n      <ByteLength>4</ByteLength>\n      <Offsets>\n        \
                    <Offset>10</Offset>\n        <Offset>-8</Offset>\n      </Offsets>\n    </CheatEntry>";
    assert!(text(&t).contains(expected), "{}", text(&t));
}

#[test]
fn quotes_of_a_description_are_kept_as_they_were() {
    let mut t = table(TABLE);
    let script = key(&t, "No quotes");
    t.rename(script, "Renamed").unwrap();
    assert_eq!(text(&t), TABLE.replace("No quotes", "Renamed"));
    assert!(matches!(t.edit(script, &health()), Err(Error::NoEntry)), "a script has no value to edit");
}

#[test]
fn added_entries_can_be_removed_without_a_trace() {
    let mut t = table(TABLE);
    let player = key(&t, "Player");
    let first = t.add(Some(player), &health()).unwrap();
    assert_eq!(fields(&t, first), health());
    assert!(
        text(&t)
            .contains("        <CheatEntry>\n          <ID>11</ID>\n          <Description>\"Ammo\"</Description>\n")
    );
    let inside = Fields { offsets: vec!["8".into()], ..health() };
    let nested = t.add(Some(first), &inside).unwrap();
    let e = t.entry(nested).unwrap();
    assert_eq!((e.depth, t.entries()[e.parent.unwrap()].key), (2, first));
    let last = t.add(None, &health()).unwrap();
    assert_eq!(t.entries().last().unwrap().key, last);
    for gone in [last, first] {
        t.remove(gone).unwrap();
        assert!(t.entry(gone).is_none());
    }
    assert!(t.entry(nested).is_none());
    assert_eq!(text(&t), TABLE);
    assert!(matches!(t.remove(first), Err(Error::NoEntry)));
}

#[test]
fn entries_move_with_their_content_and_key() {
    let mut t = table(TABLE);
    let (player, health, name) = (key(&t, "Player"), key(&t, "Health & armor"), key(&t, "Name"));
    let order = |t: &Table| t.entries().iter().map(|e| (e.key, e.depth)).collect::<Vec<_>>();
    let before = order(&t);
    t.move_to(name, Some(player)).unwrap();
    assert_eq!(order(&t), [(player, 0), (health, 1), (name, 1), (before[2].0, 0)]);
    t.move_to(name, None).unwrap();
    assert_eq!(order(&t), before);
    let group = t.add_group(None, "Weapons").unwrap();
    assert_eq!(t.entry(group).unwrap().kind, EntryKind::Group);
    t.move_to(player, Some(group)).unwrap();
    assert_eq!(order(&t), [(before[2].0, 0), (name, 0), (group, 0), (player, 1), (health, 2)]);
    assert!(matches!(t.move_to(group, Some(health)), Err(Error::IntoItself)));
    assert!(matches!(t.move_to(group, Some(group)), Err(Error::IntoItself)));
    assert!(text(&t).contains("<!-- kept -->"));
}

#[test]
fn a_new_table_works_from_the_start() {
    let mut t = Table::default();
    assert!(t.entries().is_empty());
    let group = t.add_group(None, "A & B").unwrap();
    let entry = t.add(Some(group), &Fields { offsets: vec!["8".into()], ..health() }).unwrap();
    assert_eq!(t.entry(group).unwrap().description, "A & B");
    let again = table(&text(&t));
    assert_eq!(fields(&again, key(&again, "Ammo")), fields(&t, entry));
    let expected = "  <CheatEntries>\n    <CheatEntry>\n      <ID>0</ID>\n      <Description>\"A &amp; B\"</Description>\n      \
                    <GroupHeader>1</GroupHeader>\n      <CheatEntries>\n        <CheatEntry>\n          <ID>1</ID>\n";
    assert!(text(&t).contains(expected), "{}", text(&t));
}

#[test]
fn other_layouts_are_followed() {
    // Windows line ends and tabs.
    let mut t = table(&TABLE.replace("  ", "\t").replace('\n', "\r\n"));
    t.add(None, &health()).unwrap();
    assert!(text(&t).contains("\r\n\t\t<CheatEntry>\r\n\t\t  <ID>11</ID>\r\n"));
    assert!(!text(&t).replace("\r\n", "").contains('\n'));
    // Everything on one line.
    let mut t = table("<CheatTable><CheatEntries/></CheatTable>");
    let entry = t.add(None, &Fields { offsets: vec!["8".into()], ..health() }).unwrap();
    assert!(!text(&t).contains('\n'));
    assert_eq!(fields(&t, entry).offsets, ["8"]);
    // No list of entries at all, and another encoding.
    let mut t = table("<?xml version=\"1.0\" encoding=\"windows-1250\"?><CheatTable></CheatTable>");
    t.add(None, &Fields { description: "Život".into(), ..health() }).unwrap();
    assert!(t.source().is_ascii());
    assert_eq!(t.entries()[0].description, "Život");
}

#[test]
fn bytes_that_are_not_text_survive() {
    let mut source = TABLE.as_bytes().to_vec();
    let at = TABLE.find("No quotes").unwrap();
    source[at] = 0xe8;
    let mut t = Table::parse(source.clone()).unwrap();
    t.rename(key(&t, "Name"), "Title").unwrap();
    let mut expected = TABLE.replace("\"Name\"", "\"Title\"").into_bytes();
    expected[at] = 0xe8;
    assert_eq!(t.source(), expected);
}

#[test]
fn refuses_what_is_not_a_table() {
    let parse = |s: &str| Table::parse(s.as_bytes().to_vec());
    assert!(matches!(parse("{\"message\":\"Not Found\"}"), Err(Error::NotATable)));
    assert!(matches!(parse("<html></html>"), Err(Error::NotATable)));
    assert!(matches!(parse(""), Err(Error::NotATable)));
    assert!(matches!(parse(&TABLE[..TABLE.len() / 2]), Err(Error::Damaged { .. })));
    let deep = "<CheatEntries><CheatEntry>".repeat(200);
    assert!(matches!(parse(&format!("<CheatTable>{deep}")), Err(Error::Damaged { .. })));
}

#[test]
fn saving_is_atomic_and_notices_other_programs() {
    let dir = run::dir().join("saving");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.CT");
    fs::write(&file, TABLE).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let link = dir.join("link.CT");
    std::os::unix::fs::symlink("a.CT", &link).unwrap();

    let (data, stamp) = read(&link).unwrap();
    assert_eq!(data, TABLE.as_bytes());
    let stamp = write(&link, b"new", Some(&stamp)).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"new");
    assert!(link.is_symlink());
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
    let stamp = write(&file, b"newer", Some(&stamp)).unwrap();

    fs::write(&file, "from elsewhere").unwrap();
    assert!(matches!(write(&file, b"lost?", Some(&stamp)), Err(Error::ChangedOnDisk)));
    assert_eq!(fs::read(&file).unwrap(), b"from elsewhere");
    write(&file, b"on purpose", None).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"on purpose");

    // A directory without the right to write: the old file stays and nothing is left behind.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let denied = write(&file, b"lost?", None);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(denied, Err(Error::Io(_))));
    assert_eq!(fs::read(&file).unwrap(), b"on purpose");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);

    assert!(matches!(read(&dir), Err(Error::NotATable | Error::Io(_))));
    assert!(matches!(read(&dir.join("missing.CT")), Err(Error::Io(_))));
    let large = dir.join("large.CT");
    fs::File::create(&large).unwrap().set_len(stopar_table::MAX_FILE + 1).unwrap();
    assert!(matches!(read(&large), Err(Error::TooLarge)));
    run::finish();
}

#[test]
fn editing_a_script_changes_only_its_lines() {
    let script = "  [ENABLE]\n// a &gt; b, &apos;c&apos;\n\tmov eax,1\n[DISABLE]\n&#x64;b 1  ";
    for end in ["\n", "\r\n"] {
        let source = TABLE.replace("[ENABLE]\n{$lua}\n[DISABLE]", script).replace('\n', end);
        let mut table = table(&source);
        let key = key(&table, "No quotes");
        let old = table.script(key).unwrap();
        assert_eq!(old, "  [ENABLE]\n// a > b, 'c'\n\tmov eax,1\n[DISABLE]\ndb 1  ");
        table.set_script(key, &old).unwrap();
        assert_eq!(text(&table), source);
        table.set_script(key, &old.replace("eax,1", "eax,<2>\n\tnop")).unwrap();
        assert_eq!(text(&table), source.replace("eax,1", &format!("eax,&lt;2&gt;{end}\tnop")));
        table.set_script(key, &old).unwrap();
        assert_eq!(text(&table), source);
        for new in ["", "x", "x\ny", "[DISABLE]\ndb 1  ", "  [ENABLE]", &format!("{old}\n{old}")] {
            table.set_script(key, new).unwrap();
            assert_eq!(table.script(key).as_deref(), Some(new));
        }
        assert_eq!(table.entries().len(), 4);
    }
}

#[test]
fn scripts_can_be_added() {
    let mut table = table(TABLE);
    let group = key(&table, "Player");
    let source = "[ENABLE]\na < b\n[DISABLE]\n";
    let key = table.add_script(Some(group), "No \"damage\" & more", source).unwrap();
    let entry = table.entry(key).unwrap();
    assert_eq!((entry.description.as_str(), &entry.kind), ("No \"damage\" & more", &EntryKind::Script { lua: false }));
    assert_eq!(table.script(key).as_deref(), Some(source));
    let reopened = Table::parse(table.source().to_vec()).unwrap();
    assert_eq!(reopened.entries().len(), 5);
    assert!(text(&table).contains("          <VariableType>Auto Assembler Script</VariableType>\n"));
    table.remove(key).unwrap();
    assert_eq!(text(&table), TABLE);
    assert!(matches!(table.set_script(group, "x"), Err(Error::NoEntry)) && table.script(group).is_none());
}

#[test]
fn unusual_script_elements_can_be_edited() {
    for (old, before) in
        [("<AssemblerScript/>", ""), ("", ""), ("<AssemblerScript><![CDATA[a < b\nc]]></AssemblerScript>", "a < b\nc")]
    {
        let entry = format!("<VariableType>Auto Assembler Script</VariableType>{old}");
        let source = format!("<CheatTable><CheatEntries><CheatEntry>{entry}</CheatEntry></CheatEntries></CheatTable>");
        let mut table = table(&source);
        let key = table.entries()[0].key;
        assert_eq!(table.script(key).as_deref(), Some(before));
        table.set_script(key, "nop\nnop").unwrap();
        assert_eq!((table.script(key).as_deref(), table.entries().len()), (Some("nop\nnop"), 1));
        assert_eq!(table.entries()[0].key, key);
    }
}
