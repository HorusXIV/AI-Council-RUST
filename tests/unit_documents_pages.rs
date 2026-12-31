use ai_council::documents::pages::{Kind, pages};

const WORDS: &str = "The office finished many tasks in December, and more are waiting. ";

fn head() -> String {
    format!(
        "page   num  type   width height color comp bpc  enc interp  object ID x-ppi y-ppi size ratio\n{}\n",
        "-".repeat(90)
    )
}

fn picture_with(page: i64, width: i64, height: i64, ppi: i64, kind: &str) -> String {
    let size = format!("{kind:<6} {width} {height}");
    format!(
        "{page:4}     0 {size}  rgb     3   8  jpeg   no        12  0   {ppi}   {ppi}  310K  25%\n"
    )
}

fn picture(page: i64) -> String {
    picture_with(page, 1240, 1754, 150, "image")
}

fn kinds(count: i64, text: &str, images: &str) -> Vec<Kind> {
    let listing = format!("{}{images}", head());
    pages(count, text, &listing)
        .into_iter()
        .map(|page| page.kind)
        .collect()
}

#[test]
fn test_every_kind() {
    let text = format!("{WORDS}\x0c\x0c{WORDS}\x0cPage 4\x0c\x0c12\x0c");
    let images = format!(
        "{}{}{}{}",
        picture(2),
        picture(3),
        picture(4),
        picture_with(5, 100, 100, 150, "image")
    );
    let expected = vec![
        Kind::Text,
        Kind::Scan,
        Kind::Mixed,
        Kind::Scan,
        Kind::Empty,
        Kind::Text,
    ];
    assert_eq!(kinds(6, &text, &images), expected);
    let listing = format!("{}{images}", head());
    let numbers: Vec<i64> = pages(6, &text, &listing)
        .into_iter()
        .map(|page| page.number)
        .collect();
    assert_eq!(numbers, vec![1, 2, 3, 4, 5, 6]);
}

#[test]
fn test_missing_and_additional_pages() {
    assert_eq!(
        kinds(3, WORDS, ""),
        vec![Kind::Text, Kind::Empty, Kind::Empty]
    );
    assert_eq!(
        kinds(1, &format!("{WORDS}\x0cmore\x0c"), ""),
        vec![Kind::Text]
    );
    assert_eq!(kinds(0, "", ""), Vec::<Kind>::new());
}

#[test]
fn test_small_pictures_add_up() {
    let strip = picture_with(1, 1200, 300, 150, "image");
    assert_eq!(kinds(1, "\x0c", &strip), vec![Kind::Empty]);
    assert_eq!(
        kinds(1, "\x0c", &format!("{strip}{strip}")),
        vec![Kind::Scan]
    );
}

#[test]
fn test_what_is_no_picture() {
    let lines = vec![
        picture_with(1, 1240, 1754, 150, "smask"),
        picture_with(1, 1240, 1754, 150, "mask"),
        picture_with(1, 1240, 1754, 0, "image"),
        "1 broken\n".to_string(),
        "\n".to_string(),
    ];
    for line in lines {
        assert_eq!(kinds(1, "\x0c", &line), vec![Kind::Empty], "{line:?}");
    }
}

#[test]
fn test_text_that_cannot_be_used() {
    for bad in ["\u{fffd}", "\u{e001}", "\x02"] {
        let unusable = format!("{WORDS}{}", bad.repeat(20));
        let found = pages(1, &unusable, &head());
        let page = &found[0];
        assert_eq!((page.kind, page.text.as_str()), (Kind::Scan, ""));
        let usable = format!("{}{}", WORDS.repeat(5), bad.repeat(3));
        let found = pages(1, &usable, &head());
        let page = &found[0];
        assert_eq!(page.kind, Kind::Text);
        assert!(!page.text.is_empty());
    }
}

#[test]
fn test_the_layout_stays() {
    let found = pages(1, "\n\n  Name   Tasks  \n  Ada       17 \n\n\x0c", "");
    let page = &found[0];
    assert_eq!(page.text, "  Name   Tasks\n  Ada       17");
}
