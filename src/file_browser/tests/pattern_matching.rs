use super::super::NamePattern;

fn matches(pattern: &str, name: &str) -> bool {
    NamePattern::new(pattern)
        .expect("pattern should not be blank")
        .matches_key(&name.to_lowercase())
}

#[test]
fn star_matches_any_number_of_characters() {
    assert!(matches("config*linux.txt", "config-my-linux.txt"));
    assert!(matches("config*linux.txt", "configlinux.txt"));
    assert!(!matches("config*linux.txt", "my-config-linux.txt"));
    assert!(!matches("config*linux.txt", "config-linux.txt.bak"));
    assert!(matches("*", "anything"));
    assert!(matches("*.tar.*", "a.tar.b.tar.gz"));
    assert!(matches("*ab*abc", "abababc"));
    assert!(matches("a**", "a"));
}

#[test]
fn question_mark_matches_exactly_one_character() {
    assert!(matches("?bela*", "1bela.txt"));
    assert!(matches("?bela*", "ábela"));
    assert!(!matches("?bela*", "bela.txt"));
    assert!(!matches("?bela*", "12bela.txt"));
    assert!(!matches("a?", "a"));
}

#[test]
fn other_special_characters_are_literal() {
    assert!(matches("a.c*", "a.c"));
    assert!(!matches("a.c*", "abc"));
    assert!(matches("[1]*", "[1] song.mp3"));
    assert!(!matches("[1]*", "1 song.mp3"));
}

#[test]
fn case_is_ignored_including_accented_letters() {
    assert!(matches("ÁRVÍZ*", "árvíztűrő.txt"));
    assert!(matches("*.jpg", "PHOTO.JPG"));
    assert!(matches("árvíz", "Az Árvíz.txt"));
}

#[test]
fn pattern_without_wildcards_matches_part_of_the_name() {
    assert!(matches(".conf", "foot.conf"));
    assert!(matches(".conf", "foot.conf.bak"));
    assert!(!matches(".conf", "foot.toml"));
}

#[test]
fn blank_pattern_is_rejected() {
    assert!(NamePattern::new("").is_none());
    assert!(NamePattern::new("  ").is_none());
}
