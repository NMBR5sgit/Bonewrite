mod common;

use bw_templates::{Template, TemplateError, load_dir};

const GOOD: &str = r#"
format = "bonewrite.template/1"
id = "good"
name = "Good"
family = "test"
reference_size = 1.0

[[parameters]]
name = "n"
type = "int"
default = 3
min = 1
max = 10

[[landmarks]]
name = "a"
pos = [0.0, 0.0, 0.0]

[[landmarks]]
name = "b"
pos = [0.0, 1.0, 0.0]

[[modules]]
id = "m"
kind = "spine"
path = ["a", "b"]
segments = "${n}"
"#;

fn with(extra: &str) -> String {
    format!("{GOOD}\n{extra}")
}

fn issues(text: &str) -> Vec<String> {
    match Template::parse(text, "t.toml") {
        Err(TemplateError::Invalid { issues, .. }) => issues.into_iter().map(|i| format!("{}: {}", i.path, i.message)).collect(),
        Err(e) => vec![e.to_string()],
        Ok(_) => Vec::new(),
    }
}

#[test]
fn good_file_parses_and_round_trips() {
    let t = Template::parse(GOOD, "good.toml").expect("parse");
    assert_eq!(t.id, "good");
    let again = Template::parse(&t.to_toml().expect("to_toml"), "again.toml").expect("reparse");
    assert_eq!(t, again);
}

#[test]
fn syntax_error_reports_position() {
    let e = Template::parse("id = \"x\"\n[[modules\n", "bad.toml").expect_err("syntax");
    let TemplateError::Parse { message, source } = &e else { panic!("{e:?}") };
    assert_eq!(source, "bad.toml");
    assert!(message.contains("line 2") || message.contains("2:"), "{message}");
}

#[test]
fn unknown_module_type_is_rejected() {
    let text = GOOD.replace("kind = \"spine\"", "kind = \"banana\"");
    let e = Template::parse(&text, "t.toml").expect_err("kind");
    assert!(e.to_string().contains("banana"), "{e}");
}

#[test]
fn unknown_keys_are_rejected() {
    let text = GOOD.replace("segments = \"${n}\"", "segments = \"${n}\"\nsegmnts = 2");
    assert!(Template::parse(&text, "t.toml").is_err());
}

#[test]
fn bad_attach_references() {
    let unknown = with("[[modules]]\nid = \"x\"\nkind = \"leg\"\nattach = \"nothing@last\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n");
    assert!(issues(&unknown).iter().any(|i| i.contains("attach") && i.contains("nothing")), "{:?}", issues(&unknown));
    let later = with("[[modules]]\nid = \"x\"\nkind = \"leg\"\nattach = \"y@last\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n[[modules]]\nid = \"y\"\nkind = \"leg\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n");
    assert!(!issues(&later).is_empty(), "attaching to a later module must fail");
    let selector = with("[[modules]]\nid = \"x\"\nkind = \"leg\"\nattach = \"m@middle\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n");
    assert!(!issues(&selector).is_empty());
}

#[test]
fn self_attach_is_rejected() {
    let text = with("[[modules]]\nid = \"x\"\nkind = \"leg\"\nattach = \"x@last\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n");
    assert!(issues(&text).iter().any(|i| i.contains("attach")), "{:?}", issues(&text));
}

#[test]
fn out_of_range_numbers_are_rejected() {
    for (what, text) in [
        ("default above max", GOOD.replace("default = 3", "default = 99")),
        ("min above max", GOOD.replace("min = 1", "min = 20")),
        ("zero segments", GOOD.replace("segments = \"${n}\"", "segments = 0")),
        ("huge segments", GOOD.replace("segments = \"${n}\"", "segments = 100000")),
        ("unknown parameter in expression", GOOD.replace("${n}", "${missing}")),
        ("reference size zero", GOOD.replace("reference_size = 1.0", "reference_size = 0.0")),
        ("single point path", GOOD.replace("path = [\"a\", \"b\"]", "path = [\"a\"]")),
        ("unknown landmark in path", GOOD.replace("path = [\"a\", \"b\"]", "path = [\"a\", \"zzz\"]")),
        ("wrong format version", GOOD.replace("bonewrite.template/1", "bonewrite.template/9")),
        ("duplicate module id", with("[[modules]]\nid = \"m\"\nkind = \"leg\"\npath = [[0.0, 0.0, 0.0], [0.0, -1.0, 0.0]]\n")),
        ("duplicate landmark", with("[[landmarks]]\nname = \"a\"\npos = [1.0, 0.0, 0.0]\n")),
    ] {
        assert!(!issues(&text).is_empty(), "{what} was accepted");
    }
}

#[test]
fn load_dir_reports_every_bad_file_and_keeps_the_good_ones() {
    let dir = std::env::temp_dir().join(format!("bw_templates_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).expect("write");
    write("a_good.toml", GOOD);
    write("b_syntax.toml", "this is = = not toml");
    write("c_kind.toml", &GOOD.replace("id = \"good\"", "id = \"other\"").replace("spine", "banana"));
    write("d_dup.toml", GOOD);
    write("e_good2.toml", &GOOD.replace("id = \"good\"", "id = \"good2\""));
    write("notes.txt", "ignored: not a template file");
    std::fs::write(dir.join("f_binary.toml"), [0xff_u8, 0xfe, 0x00]).expect("write");
    let r = load_dir(&dir).expect("dir readable");
    let ids: Vec<&str> = r.templates.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["good", "good2"]);
    let bad: Vec<&str> = r.errors.iter().map(|e| e.file.rsplit(['\\', '/']).next().unwrap_or("")).collect();
    assert_eq!(bad, ["b_syntax.toml", "c_kind.toml", "d_dup.toml", "f_binary.toml"], "{:?}", r.errors);
    assert!(!r.is_clean());
    let dup = r.errors.iter().find(|e| e.file.ends_with("d_dup.toml")).expect("dup");
    assert!(dup.error.to_string().contains("already defined"), "{}", dup.error);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(load_dir(&dir).is_err(), "a missing directory is an error, not an empty result");
}
