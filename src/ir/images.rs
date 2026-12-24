//! A refusal of images, as servers word it.

use super::overflow::says;

/// Text that says a model takes no images, one entry per way a server words
/// it; matched by [`says`].
const IMAGES_REFUSED: &[&str] = &[
    // vLLM: "<model> is not a multimodal model"
    "not a multimodal model",
    // vLLM: "At most 0 image(s) may be provided in one prompt."
    "at most 0 image(s)",
    // llama.cpp, without an mmproj file
    "image input is not supported",
    // LM Studio
    "model does not support images. please use a model that does",
    // Servers whose message type holds text only, DeepSeek's API among them
    "unknown variant `image_url`, expected `text`",
    // OpenAI
    "image_url is only supported by certain models",
    // OpenRouter
    "no endpoints found that support image input",
    // Ollama
    "missing data required for image input",
    // The Anthropic API, and another router's answer
    "does not support image input",
];

/// Whether an error's message says that the model takes no images.
pub fn refuses_images(message: &str) -> bool {
    says(message, IMAGES_REFUSED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_that_takes_no_images_is_recognised_by_the_servers_words() {
        for message in [
            "Qwen/Qwen3.5-32B is not a multimodal model",
            "At most 0 image(s) may be provided in one prompt.",
            "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj",
            "Model does not support images. Please use a model that does.",
            "Failed to deserialize the JSON body into the target type: messages[1]: unknown variant `image_url`, expected `text` at line 1 column 90",
            "Invalid content type. image_url is only supported by certain models.",
            "No endpoints found that support image input",
            "this model is missing data required for image input",
            "'claude-local' does not support image input.",
            "org/local-model does not support image input.",
        ] {
            assert!(refuses_images(message), "{message}");
        }
    }

    #[test]
    fn a_refusal_of_one_image_is_not_one_of_images() {
        for message in [
            "At most 10 image(s) may be provided in one prompt.",
            "At most 1 image(s) may be provided in one prompt.",
            "messages.1.content.0.image.source.base64.data: image exceeds 5 MB maximum",
            "Could not process image",
            "This model does not support images larger than 2048 pixels",
            "audio input is not supported",
            "",
        ] {
            assert!(!refuses_images(message), "{message}");
        }
    }
}
