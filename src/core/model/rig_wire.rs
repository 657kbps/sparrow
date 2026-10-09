//! Bind Rig's history adaptation to Sparrow's resolved model capabilities.
//! Rig still owns all protocol encoding/replay rules; its builtin model-name
//! guesses must not silently remove images that Sparrow's catalog/config allows.
use rig_core::{
    completion::{
        Accepts, CompletionRequest, LaterSystem, Media, Pairing, Place, ReplayTarget,
        options::{OptionFields, OptionMap},
    },
    error::EncodeError,
    message::{Api, AssistantContent, DocumentSourceKind, Origin},
    operation::Completion,
    providers::openai::wire::OpenAiWire,
    wire::{Descriptor, Encoded, Mode, Wire, WireFrame},
};
use serde_json::{Map, Value};

#[derive(Clone, Debug)]
pub(super) struct ConfiguredWire {
    inner: OpenAiWire,
    images: bool,
}
impl ConfiguredWire {
    pub(super) fn new(inner: OpenAiWire, images: bool) -> Self {
        Self { inner, images }
    }

    fn target(&self) -> &dyn ReplayTarget {
        self.inner.describe().replay.expect("OpenAI replay target")
    }
}

impl Wire for ConfiguredWire {
    type Op = Completion;
    type Payload = Encoded;
    type Frame = WireFrame;
    type Decoder<'id> = <OpenAiWire as Wire>::Decoder<'id>;
    type Reassembler = <OpenAiWire as Wire>::Reassembler;

    fn describe(&self) -> Descriptor<'_> {
        self.inner.describe().replay(self)
    }

    fn encode(&self, request: CompletionRequest, mode: Mode) -> Result<Encoded, EncodeError> {
        self.inner.encode(request, mode)
    }

    fn decoder<'id>(&self) -> Self::Decoder<'id> {
        self.inner.decoder()
    }

    fn reassembler(&self) -> Self::Reassembler {
        self.inner.reassembler()
    }
}

// Forward every non-image policy, including native replay identities, reasoning
// pairing, option mapping and tool IDs. Do not substitute generic replay defaults.
macro_rules! forward_replay {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(fn $name(&self $(, $arg: $ty)*) -> $ret {
            self.target().$name($($arg),*)
        })*
    };
}

impl ReplayTarget for ConfiguredWire {
    fn accepts(&self, model: &str) -> Accepts {
        let mut accepts = self.target().accepts(model);
        accepts.user_images = self.images;
        accepts.tool_result_images = self.images
            && match &self.inner {
                OpenAiWire::Chat(chat) => chat.provider.dialect.quirks.supports_image_tool_results,
                OpenAiWire::Responses(_) => true,
            };
        accepts
    }

    fn encodes(&self, model: &str, media: Media<'_>) -> bool {
        if let Media::Image(image, place @ (Place::User | Place::ToolResult)) = media {
            let accepts = self.accepts(model);
            let allowed = match place {
                Place::User => accepts.user_images,
                Place::ToolResult => accepts.tool_result_images,
                Place::Assistant => false,
            };
            // Sparrow projects validated tool images as data URLs. Both OpenAI
            // encoders carry URLs, even when a dialect's builtin model/form rules
            // say "text only" (e.g. DeepSeek). Other forms retain Rig's checks.
            if matches!(image.data, DocumentSourceKind::Url(_)) {
                return allowed;
            }
        }
        self.target().encodes(model, media)
    }

    forward_replay! {
        fn api(&self) -> Api;
        fn provider(&self) -> &str;
        fn model(&self) -> &str;
        fn map_options(&self, request: &CompletionRequest, fields: OptionFields<'_>) -> OptionMap;
        fn normalize_tool_call_id(&self, id: &str, model: &str, source: Option<&Origin>) -> String;
        fn continues_stored(&self, request: &CompletionRequest) -> bool;
        fn declares_tools(&self, request: &CompletionRequest) -> bool;
        fn identity(&self, item: &Value) -> Map<String, Value>;
        fn call_id_slot(&self) -> Option<&'static str>;
        fn states_finish_reason(&self) -> bool;
        fn binds_context(&self, model: &str) -> bool;
        fn drops_unbound_items(&self, request: &CompletionRequest) -> bool;
        fn takes_documents(&self) -> bool;
        fn needs_next(&self, item: &Value) -> bool;
        fn hosted_pair(&self, item: &Value) -> Option<(Pairing, String)>;
        fn starts_with_user(&self) -> bool;
        fn later_system(&self, model: &str) -> LaterSystem;
        fn alternates_roles(&self) -> bool;
        fn hosted_needs_tools(&self) -> bool;
        fn result_parts(&self, model: &str) -> bool;
        fn sends_alone(&self, block: &AssistantContent) -> bool;
    }
    // Chat/Responses are explicitly selected before wrapping; route stays None
    // so preparation/folding cannot bypass this capability override.
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::{
        message::Image,
        providers::openai::{OpenAIConfig, Route, wire::DEEPSEEK},
    };

    #[test]
    fn deepseek_vision_config_overrides_both_sdk_model_and_media_form_guesses() {
        let inner = OpenAiWire::new(
            OpenAIConfig::with_key(&DEEPSEEK, "test-key").with_route(Route::Chat),
            "deepseek-flash",
        );
        let image = Image {
            data: DocumentSourceKind::Url("data:image/png;base64,iVBORw0KGgo=".into()),
            media_type: None,
            detail: None,
            native: None,
        };
        let vision = ConfiguredWire::new(inner, true);
        let target = vision.target();
        // These are the two independent SDK filters responsible for replacing
        // configured vision images with a "model does not support images" note.
        assert!(!target.accepts("deepseek-flash").user_images);
        assert!(!target.encodes("deepseek-flash", Media::Image(&image, Place::User)));
        assert!(vision.accepts("deepseek-flash").user_images);
        assert!(vision.encodes("deepseek-flash", Media::Image(&image, Place::User)));
        // Model vision support does not make Chat's tool-result slot multimodal.
        assert!(!vision.accepts("deepseek-flash").tool_result_images);
        assert!(!vision.encodes("deepseek-flash", Media::Image(&image, Place::ToolResult)));
        assert_eq!(vision.api(), target.api());
        assert_eq!(
            vision.accepts("deepseek-flash").tools,
            target.accepts("deepseek-flash").tools
        );

        let text = ConfiguredWire::new(vision.inner.clone(), false);
        assert!(!text.accepts("deepseek-flash").user_images);
        assert!(!text.encodes("deepseek-flash", Media::Image(&image, Place::User)));
    }
}
