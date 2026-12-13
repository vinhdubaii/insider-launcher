//! Turns the markdown body of a Modrinth project into blocks Slint can show.
//!
//! Slint's `StyledText` shows bold, italics, links and lists, but no
//! headings, images, tables, quotes or HTML. Project pages use all of those,
//! so the body is cut into blocks. Headings, code, quotes and images become
//! their own blocks and everything else is rewritten as markdown that only
//! uses what `StyledText` understands. HTML is reduced to its text, `<br>`
//! and `<img>`.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Descriptions longer than this are cut, they would only slow the page down.
const MAX_CHARS: usize = 60_000;
/// Pictures shown per description.
const MAX_IMAGES: usize = 12;
/// Badge services, their pictures are not worth a row on the page.
const BADGE_HOSTS: &[&str] = &[
    "img.shields.io",
    "shields.io",
    "badgen.net",
    "badges.gitter.im",
    "forthebadge.com",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading { level: u8, text: String },
    /// Markdown limited to what `StyledText` can show.
    Text(String),
    Quote(String),
    Code(String),
    Image { url: String, alt: String },
    Rule,
}

/// Splits a project description into blocks.
pub fn parse(markdown: &str) -> Vec<Block> {
    let markdown = match markdown.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => &markdown[..end],
        None => markdown,
    };

    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);

    let mut converter = Converter::default();
    for event in Parser::new_ext(markdown, options) {
        converter.event(event);
    }
    converter.flush(false);
    converter.blocks
}

#[derive(Default)]
struct Converter {
    blocks: Vec<Block>,
    /// Markdown of the text block being built.
    buf: String,
    /// One entry per open list, holding the next number of ordered lists.
    lists: Vec<Option<u64>>,
    quote_depth: usize,
    /// Level and plain text of the open heading.
    heading: Option<(u8, String)>,
    code: Option<String>,
    /// Address and description of the open image.
    image: Option<(String, String)>,
    /// Pictures of the current paragraph, shown after its text.
    pending: Vec<Block>,
    /// Where the `[` of each open link sits in `buf`, with its address.
    links: Vec<(usize, String)>,
    images_seen: usize,
}

impl Converter {
    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text),
            Event::Code(code) => self.inline_code(&code),
            Event::SoftBreak => self.space(),
            Event::HardBreak => self.line_break(),
            Event::Html(html) | Event::InlineHtml(html) => self.html(&html),
            Event::Rule => {
                self.flush(false);
                self.blocks.push(Block::Rule);
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush(false);
                self.heading = Some((level as u8, String::new()));
            }
            Tag::BlockQuote(_) => {
                self.flush(false);
                self.quote_depth += 1;
            }
            Tag::CodeBlock(_) => {
                self.flush(false);
                self.code = Some(String::new());
            }
            Tag::List(first) => {
                if !self.lists.is_empty() && !self.buf.ends_with('\n') {
                    self.buf.push('\n');
                }
                self.lists.push(first);
            }
            Tag::Item => {
                let indent = "    ".repeat(self.lists.len().saturating_sub(1));
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ => "- ".to_string(),
                };
                self.buf.push_str(&indent);
                self.buf.push_str(&marker);
            }
            Tag::Emphasis => self.inline_mark("*"),
            Tag::Strong => self.inline_mark("**"),
            Tag::Strikethrough => self.inline_mark("~~"),
            Tag::Link { dest_url, .. } => {
                if self.in_plain_text() {
                    return;
                }
                self.links.push((self.buf.len(), dest_url.to_string()));
                self.buf.push('[');
            }
            Tag::Image { dest_url, .. } => {
                self.image = Some((dest_url.to_string(), String::new()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if self.lists.is_empty() {
                    self.buf.push_str("\n\n");
                } else {
                    self.buf.push('\n');
                }
                if !self.pending.is_empty() {
                    self.flush(self.quote_depth > 0);
                }
            }
            TagEnd::Heading(_) => {
                if let Some((level, text)) = self.heading.take() {
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        self.blocks.push(Block::Heading { level, text });
                    }
                }
            }
            TagEnd::BlockQuote(_) => {
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 {
                    self.flush(true);
                }
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    let code = code.trim_end().to_string();
                    if !code.is_empty() {
                        self.blocks.push(Block::Code(code));
                    }
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.buf.push('\n');
                }
            }
            TagEnd::Item => {
                if !self.buf.ends_with('\n') {
                    self.buf.push('\n');
                }
            }
            TagEnd::Emphasis => self.inline_mark("*"),
            TagEnd::Strong => self.inline_mark("**"),
            TagEnd::Strikethrough => self.inline_mark("~~"),
            TagEnd::Link => self.end_link(),
            TagEnd::Image => {
                if let Some((url, alt)) = self.image.take() {
                    self.add_image(&url, alt);
                }
            }
            TagEnd::TableCell => self.buf.push_str(" | "),
            TagEnd::TableHead | TagEnd::TableRow => {
                while self.buf.ends_with(" | ") {
                    self.buf.truncate(self.buf.len() - 3);
                }
                self.buf.push_str("\n\n");
            }
            _ => {}
        }
    }

    /// True while text goes somewhere that cannot hold formatting.
    fn in_plain_text(&self) -> bool {
        self.heading.is_some() || self.image.is_some() || self.code.is_some()
    }

    fn inline_mark(&mut self, mark: &str) {
        if !self.in_plain_text() {
            self.buf.push_str(mark);
        }
    }

    fn end_link(&mut self) {
        if self.in_plain_text() {
            return;
        }
        let Some((start, url)) = self.links.pop() else {
            return;
        };

        let text_is_empty = self.buf[start + 1..].trim().is_empty();
        if text_is_empty {
            // A link around nothing but pictures: keep the pictures only.
            self.buf.truncate(start);
        } else if url.starts_with("http://") || url.starts_with("https://") {
            let url = url
                .replace(' ', "%20")
                .replace('(', "%28")
                .replace(')', "%29");
            self.buf.push_str(&format!("]({url})"));
        } else {
            // Relative links and anchors lead nowhere, keep the text only.
            self.buf.remove(start);
        }
    }

    fn text(&mut self, text: &str) {
        if let Some((_, alt)) = &mut self.image {
            alt.push_str(text);
        } else if let Some(code) = &mut self.code {
            code.push_str(text);
        } else if let Some((_, heading)) = &mut self.heading {
            heading.push_str(text);
        } else {
            self.buf.push_str(&escape(text));
        }
    }

    fn inline_code(&mut self, code: &str) {
        if self.image.is_some() || self.code.is_some() {
            return;
        }
        if let Some((_, heading)) = &mut self.heading {
            heading.push_str(code);
        } else {
            self.buf.push('`');
            self.buf.push_str(&code.replace('`', ""));
            self.buf.push('`');
        }
    }

    fn space(&mut self) {
        if let Some(code) = &mut self.code {
            code.push('\n');
        } else if let Some((_, heading)) = &mut self.heading {
            heading.push(' ');
        } else if self.image.is_none() {
            self.buf.push(' ');
        }
    }

    fn line_break(&mut self) {
        if self.in_plain_text() {
            self.space();
        } else {
            self.buf.push_str("  \n");
        }
    }

    /// Ends a paragraph of HTML text.
    fn paragraph_break(&mut self) {
        if self.in_plain_text() || self.buf.trim().is_empty() {
            return;
        }
        if !self.buf.ends_with("\n\n") {
            self.buf.push_str("\n\n");
        }
    }

    fn add_image(&mut self, url: &str, alt: String) {
        let Ok(address) = url::Url::parse(url) else {
            return;
        };
        let host = address.host_str().unwrap_or_default();
        if address.scheme() != "https"
            || BADGE_HOSTS.iter().any(|badge| host.ends_with(badge))
            || self.images_seen >= MAX_IMAGES
        {
            return;
        }

        self.images_seen += 1;
        self.pending.push(Block::Image {
            url: address.to_string(),
            alt,
        });
    }

    /// Keeps the text of HTML and a few tags, drops the rest.
    fn html(&mut self, html: &str) {
        let mut rest = html;
        while let Some(open) = rest.find('<') {
            self.html_text(&rest[..open]);
            let Some(close) = rest[open..].find('>') else {
                rest = "";
                break;
            };
            self.html_tag(&rest[open + 1..open + close]);
            rest = &rest[open + close + 1..];
        }
        self.html_text(rest);
    }

    fn html_text(&mut self, text: &str) {
        let decoded = text
            .replace("&nbsp;", " ")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&");
        let words: Vec<&str> = decoded.split_whitespace().collect();
        if words.is_empty() {
            return;
        }

        let mut collapsed = words.join(" ");
        if decoded.ends_with(char::is_whitespace) {
            collapsed.push(' ');
        }
        self.text(&collapsed);
    }

    fn html_tag(&mut self, tag: &str) {
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();

        match name.as_str() {
            "br" => self.line_break(),
            "img" if !closing => {
                if let Some(source) = attribute(tag, "src") {
                    let alt = attribute(tag, "alt").unwrap_or_default();
                    self.add_image(&source, alt);
                }
            }
            "p" | "div" | "center" | "h1" | "h2" | "h3" | "h4" | "h5"
            | "h6" | "li" | "details" | "summary"
                if closing =>
            {
                self.paragraph_break();
            }
            _ => {}
        }
    }

    /// Writes out the text built so far, then the pictures that came with it.
    fn flush(&mut self, quote: bool) {
        let text = self.buf.trim().to_string();
        self.buf.clear();
        self.links.clear();

        if !text.is_empty() {
            self.blocks.push(if quote {
                Block::Quote(text)
            } else {
                Block::Text(text)
            });
        }
        let images = std::mem::take(&mut self.pending);
        self.blocks.extend(images);
    }
}

/// Reads `name="value"` out of the inside of an HTML tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let start = from + found;
        from = start + name.len();

        let before_ok = start == 0
            || lower[..start].ends_with(|c: char| c.is_whitespace());
        let after = tag[from..].trim_start();
        let Some(after) = after.strip_prefix('=') else {
            continue;
        };
        if !before_ok {
            continue;
        }

        let after = after.trim_start();
        let quote = after.chars().next()?;
        if quote == '"' || quote == '\'' {
            let value = &after[1..];
            return value.find(quote).map(|end| value[..end].to_string());
        }
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        return Some(after[..end].to_string());
    }
    None
}

/// Escapes the characters that would be read as markdown.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\*_`[]<>~&#".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(blocks: &[Block]) -> Vec<String> {
        blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn headings_and_paragraphs() {
        let blocks = parse("# Title\n\nSome **bold** and *soft* text.\n\n## Next");
        assert_eq!(
            blocks,
            vec![
                Block::Heading { level: 1, text: "Title".into() },
                Block::Text("Some **bold** and *soft* text.".into()),
                Block::Heading { level: 2, text: "Next".into() },
            ]
        );
    }

    #[test]
    fn lists_keep_their_markers() {
        let blocks = parse("- one\n- two\n\n1. first\n2. second");
        assert_eq!(
            text_of(&blocks),
            vec!["- one\n- two\n\n1. first\n2. second".to_string()]
        );
    }

    #[test]
    fn links_survive_only_when_they_can_be_opened() {
        let blocks = parse("[web](<https://example.com/a b>) and [page](/wiki)");
        assert_eq!(
            text_of(&blocks),
            vec!["[web](https://example.com/a%20b) and page".to_string()]
        );
    }

    #[test]
    fn pictures_follow_their_paragraph_and_badges_are_dropped() {
        let blocks = parse(
            "Look: ![shot](https://cdn.example.com/a.png)\n\n\
             [![badge](https://img.shields.io/x.svg)](https://example.com)",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Text("Look:".into()),
                Block::Image {
                    url: "https://cdn.example.com/a.png".into(),
                    alt: "shot".into()
                },
            ]
        );
    }

    #[test]
    fn html_keeps_text_images_and_breaks() {
        let blocks = parse(
            "<p align=\"center\"><img src=\"https://cdn.example.com/b.png\" \
             alt=\"logo\"><br>Fast &amp; small</p>",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Text("Fast \\& small".into()),
                Block::Image {
                    url: "https://cdn.example.com/b.png".into(),
                    alt: "logo".into()
                },
            ]
        );
    }

    #[test]
    fn code_quotes_and_rules_are_blocks() {
        let blocks = parse("> wise words\n\n```\nlet x = 1;\n```\n\n---\n");
        assert_eq!(
            blocks,
            vec![
                Block::Quote("wise words".into()),
                Block::Code("let x = 1;".into()),
                Block::Rule,
            ]
        );
    }

    #[test]
    fn special_characters_are_escaped() {
        let blocks = parse("1 < 2 and snake_case");
        assert_eq!(text_of(&blocks), vec!["1 \\< 2 and snake\\_case".to_string()]);
    }

    #[test]
    fn plain_http_pictures_are_not_loaded() {
        assert!(parse("![x](http://cdn.example.com/a.png)").is_empty());
    }
}
