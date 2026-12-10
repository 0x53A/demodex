use anyhow::{Result, ensure};
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd, html};
use reqwest::Url;
use serde_json::{Value, json};

// Leave space for the homeserver's metadata within Matrix's 64 KiB event limit.
pub(super) const MAX_CONTENT_BYTES: usize = 60 * 1024;

pub(super) fn message_content(text: &str) -> Result<Value> {
    ensure!(
        !text.trim().is_empty(),
        "post text must contain non-whitespace characters"
    );
    ensure!(
        text.len() <= MAX_CONTENT_BYTES,
        "post text exceeds the {MAX_CONTENT_BYTES}-byte Matrix content budget"
    );
    let plain = json!({"msgtype": "m.text", "body": text});
    ensure!(
        plain.to_string().len() <= MAX_CONTENT_BYTES,
        "post text exceeds the {MAX_CONTENT_BYTES}-byte Matrix content budget after JSON encoding"
    );

    let mut formatted_body = String::new();
    let mut has_formatting = false;
    let mut links = Vec::new();
    let mut image_depth = 0;
    let events = Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            match &event {
                Event::Text(value) => has_formatting |= value.as_ref() != &text[range],
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) | Event::SoftBreak => {
                }
                _ => has_formatting = true,
            }

            match event {
                Event::Html(raw) | Event::InlineHtml(raw) => Some(Event::Text(raw)),
                Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => None,
                Event::Start(Tag::Image { .. }) => {
                    image_depth += 1;
                    None
                }
                Event::End(TagEnd::Image) => {
                    image_depth -= 1;
                    None
                }
                Event::Start(Tag::Link {
                    link_type,
                    ref dest_url,
                    ..
                }) => {
                    let allowed = image_depth == 0
                        && (link_type == LinkType::Email
                            || Url::parse(dest_url).is_ok_and(|url| {
                                matches!(
                                    url.scheme(),
                                    "http" | "https" | "ftp" | "mailto" | "magnet"
                                )
                            }));
                    links.push(allowed);
                    allowed.then_some(event)
                }
                Event::End(TagEnd::Link) => links.pop().unwrap_or_default().then_some(event),
                _ => Some(event),
            }
        });
    html::push_html(&mut formatted_body, events);

    if has_formatting {
        let content = json!({
            "msgtype": "m.text",
            "body": text,
            "format": "org.matrix.custom.html",
            "formatted_body": formatted_body,
        });
        if content.to_string().len() <= MAX_CONTENT_BYTES {
            return Ok(content);
        }
    }
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_plain_text_and_formats_markdown() {
        let plain = "demodex_matrix_socket and *.rs\nAnother line";
        assert_eq!(
            message_content(plain).unwrap(),
            json!({"msgtype": "m.text", "body": plain})
        );

        let markdown = "**Bold** and `Vec<String>`\nsoft break\n\n```rust\na < b && c > d\n```\n\n\\*literal\\*";
        let message = message_content(markdown).unwrap();
        assert_eq!(message["body"], markdown);
        assert_eq!(message["format"], "org.matrix.custom.html");
        let html = message["formatted_body"].as_str().unwrap();
        assert!(
            html.contains("<strong>Bold</strong> and <code>Vec&lt;String&gt;</code>\nsoft break")
        );
        assert!(html.contains("<pre><code class=\"language-rust\">a &lt; b &amp;&amp; c &gt; d"));
        assert!(html.contains("<p>*literal*</p>"));
    }

    #[test]
    fn escapes_raw_html_and_filters_destinations() {
        let text = "<script>alert(1)</script>\n\n**bold** <b>raw</b> [web](https://example.org) \
                    <a@example.org> [unsafe](javascript:alert%281%29) [relative](/file) \
                    ![remote](https://example.org/image.png)";
        let message = message_content(text).unwrap();
        let html = message["formatted_body"].as_str().unwrap();
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&lt;b&gt;raw&lt;/b&gt;"));
        assert!(html.contains("<a href=\"https://example.org\">web</a>"));
        assert!(html.contains("<a href=\"mailto:a@example.org\">a@example.org</a>"));
        assert!(html.contains("unsafe relative remote"));
        assert!(!html.contains("<img"));
    }

    #[test]
    fn uses_plain_fallback_when_serialized_html_would_be_too_large() {
        let text = format!("**{}**", "&".repeat(MAX_CONTENT_BYTES / 4));
        assert_eq!(
            message_content(&text).unwrap(),
            json!({"msgtype": "m.text", "body": text})
        );
    }

    #[test]
    fn budgets_json_encoding_and_accepts_larger_posts() {
        let text = "a".repeat(MAX_CONTENT_BYTES - 64);
        assert_eq!(message_content(&text).unwrap()["body"], text);
        assert!(message_content(&"\u{1}".repeat(MAX_CONTENT_BYTES / 6)).is_err());
        assert!(message_content(&"x".repeat(MAX_CONTENT_BYTES)).is_err());
    }
}
