//! Translate ACP prompt content blocks into Sparrow's transport-neutral
//! prompt. Images, audio and binary documents become attachments; text
//! resources are embedded into the model-visible prompt.
use super::{AcpResult, invalid};
use crate::core::Prompt;
use agent_client_protocol::v1::schema::*;
use base64::Engine;
use serde_json::{Value, json};

const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 20;

pub(super) fn parse(content: Vec<ContentBlock>) -> AcpResult<Prompt> {
    let mut text_parts = Vec::new();
    let mut display_parts = Vec::new();
    let mut attachments = Vec::new();
    for block in content {
        match block {
            ContentBlock::Text(text) => {
                display_parts.push(text.text.clone());
                text_parts.push(text.text);
            }
            ContentBlock::Image(image) => {
                check_attachment_size(&image.data)?;
                attachments.push(image_part(&image.data, &image.mime_type)?);
            }
            ContentBlock::Audio(audio) => {
                check_attachment_size(&audio.data)?;
                attachments.push(audio_part(&audio.data, &audio.mime_type)?);
            }
            ContentBlock::ResourceLink(link) => text_parts.push(resource_link(&link)),
            ContentBlock::Resource(resource) => match resource.resource {
                EmbeddedResourceResource::TextResourceContents(resource) => {
                    text_parts.push(text_resource(&resource));
                }
                EmbeddedResourceResource::BlobResourceContents(resource) => {
                    check_attachment_size(&resource.blob)?;
                    let mime = resource
                        .mime_type
                        .as_deref()
                        .unwrap_or("application/octet-stream");
                    if mime.starts_with("image/") {
                        attachments.push(image_part(&resource.blob, mime)?);
                    } else if mime.starts_with("audio/") {
                        attachments.push(audio_part(&resource.blob, mime)?);
                    } else if mime == "application/pdf" {
                        attachments.push(document_part(&resource.blob, mime)?);
                    } else if let Some(text) = decode_text(&resource.blob) {
                        text_parts.push(resource_text(
                            &resource.uri,
                            resource.mime_type.as_deref(),
                            &text,
                        ));
                    } else {
                        text_parts.push(format!(
                            "[Embedded binary resource {} ({}, {} bytes); binary content is not inlined]",
                            resource.uri,
                            mime,
                            resource.blob.len().saturating_mul(3) / 4
                        ));
                    }
                }
                _ => return Err(invalid("Unsupported embedded resource type")),
            },
            _ => return Err(invalid("Unsupported prompt content block")),
        }
        if attachments.len() > MAX_ATTACHMENTS {
            return Err(invalid("Too many prompt attachments"));
        }
    }
    let text = text_parts.join("\n");
    let mut display_text = if text_parts.len() > display_parts.len()
        || display_parts.iter().any(|part| part.trim().is_empty())
    {
        let display = display_parts.join("\n");
        (!display.is_empty()).then_some(display)
    } else {
        None
    };
    if display_text.is_none() && display_parts.is_empty() {
        display_text = Some(match attachments.len() {
            0 => "[Embedded resource]".into(),
            1 => "[1 attachment]".into(),
            count => format!("[{count} attachments]"),
        });
    }
    Ok(Prompt {
        text,
        display_text,
        attachments,
    })
}

fn check_attachment_size(data: &str) -> AcpResult<()> {
    let payload = data
        .split_once(',')
        .filter(|(prefix, _)| prefix.starts_with("data:") && prefix.ends_with(";base64"))
        .map_or(data, |(_, payload)| payload);
    if payload.len().saturating_mul(3) / 4 > MAX_ATTACHMENT_BYTES {
        return Err(invalid("Prompt attachment exceeds 10 MiB"));
    }
    if base64::engine::general_purpose::STANDARD
        .decode(payload)
        .is_err()
    {
        return Err(invalid("Prompt attachment is not valid base64"));
    }
    Ok(())
}

fn image_part(data: &str, mime: &str) -> AcpResult<Value> {
    if !mime.starts_with("image/") {
        return Err(invalid("Image prompt content must have an image MIME type"));
    }
    Ok(json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{mime};base64,{data}")}
    }))
}

fn audio_part(data: &str, mime: &str) -> AcpResult<Value> {
    let format = match mime {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "audio/aac" => "aac",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/pcm16" => "pcm16",
        "audio/pcm24" => "pcm24",
        _ => return Err(invalid("Unsupported audio MIME type")),
    };
    Ok(json!({
        "type": "input_audio",
        "input_audio": {"data": data, "format": format}
    }))
}

fn document_part(data: &str, mime: &str) -> AcpResult<Value> {
    Ok(json!({
        "type": "document",
        "document": {"data": data, "media_type": mime}
    }))
}

fn resource_link(link: &ResourceLink) -> String {
    let mut label = link.title.as_deref().unwrap_or(&link.name).to_owned();
    if let Some(description) = link.description.as_deref() {
        label.push_str(": ");
        label.push_str(description);
    }
    format!(
        "[Resource link: {label} ({}{})]",
        link.uri,
        link.mime_type
            .as_deref()
            .map(|mime| format!(", {mime}"))
            .unwrap_or_default()
    )
}

fn text_resource(resource: &TextResourceContents) -> String {
    resource_text(&resource.uri, resource.mime_type.as_deref(), &resource.text)
}

fn resource_text(uri: &str, mime: Option<&str>, text: &str) -> String {
    format!(
        "<resource uri=\"{uri}\"{}>\n{text}\n</resource>",
        mime.map(|mime| format!(" mimeType=\"{mime}\""))
            .unwrap_or_default()
    )
}

fn decode_text(data: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: impl Into<String>) -> ContentBlock {
        ContentBlock::Text(TextContent::new(value))
    }

    #[test]
    fn converts_images_audio_and_embedded_text() {
        let prompt = parse(vec![
            text("inspect"),
            ContentBlock::Image(ImageContent::new("aGVsbG8=", "image/png")),
            ContentBlock::Audio(AudioContent::new("aGVsbG8=", "audio/wav")),
            ContentBlock::Resource(EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(
                    TextResourceContents::new("fn main() {}", "file:///src/main.rs")
                        .mime_type("text/rust"),
                ),
            )),
        ])
        .unwrap();
        assert_eq!(
            prompt.text,
            "inspect\n<resource uri=\"file:///src/main.rs\" mimeType=\"text/rust\">\nfn main() {}\n</resource>"
        );
        assert_eq!(prompt.display_text.as_deref(), Some("inspect"));
        assert_eq!(prompt.attachments.len(), 2);
        assert_eq!(prompt.attachments[0]["type"], "image_url");
        assert_eq!(prompt.attachments[1]["type"], "input_audio");
        assert_eq!(prompt.attachments[1]["input_audio"]["format"], "wav");
    }

    #[test]
    fn accepts_attachment_only_prompts() {
        let prompt = parse(vec![ContentBlock::Image(ImageContent::new(
            "aGVsbG8=",
            "image/jpeg",
        ))])
        .unwrap();
        assert!(prompt.text.is_empty());
        assert_eq!(prompt.attachments.len(), 1);
    }

    #[test]
    fn rejects_oversized_and_invalid_attachments() {
        assert!(
            parse(vec![ContentBlock::Image(ImageContent::new(
                "not base64!",
                "image/png"
            ))])
            .is_err()
        );
        let huge = "A".repeat(MAX_ATTACHMENT_BYTES * 2);
        assert!(
            parse(vec![ContentBlock::Image(ImageContent::new(
                huge,
                "image/png"
            ))])
            .is_err()
        );
    }

    #[test]
    fn resource_links_remain_references() {
        let prompt = parse(vec![ContentBlock::ResourceLink(ResourceLink::new(
            "main.rs",
            "file:///src/main.rs",
        ))])
        .unwrap();
        assert!(prompt.text.contains("Resource link: main.rs"));
        assert!(prompt.attachments.is_empty());
    }
}
