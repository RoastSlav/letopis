//! The `show_images` tool: marks the shown images to attach to the answer, by number.

use super::{Tool, ToolCtx, raise};
use async_trait::async_trait;
use serde_json::Value;

/// Marks the images to attach to the answer: `show_images {"numbers": [int]}`. The
/// numbers are checked against the images shown (rule R12: numbers, never paths) and
/// recorded in [`super::ToolCtx::shown`] for the reply.
#[derive(Debug, Default)]
pub struct ShowImages;

#[async_trait]
impl Tool for ShowImages {
    fn name(&self) -> &str {
        "show_images"
    }

    fn describe(&self) -> &str {
        "show_images {\"numbers\": [int]} — attach the images with these numbers (from \
         IMAGES YOU CAN SHOW) to your answer; call it before answering when an image helps"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let numbers = args
            .get("numbers")
            .and_then(Value::as_array)
            .ok_or("\"numbers\" must be an array of image numbers")?;
        let mut picked: Vec<usize> = Vec::new();
        for number in numbers {
            let whole = number
                .as_u64()
                .ok_or("image numbers must be whole numbers")?;
            let n = usize::try_from(whole).map_err(|_| "image numbers must be whole numbers")?;
            if n == 0 || n > ctx.numbered_images.len() {
                return Err(format!(
                    "image number {n} is not in the list; the images are numbered 1..={}",
                    ctx.numbered_images.len()
                ));
            }
            picked.push(n);
        }
        let mut shown = ctx
            .shown
            .lock()
            .map_err(|_| "the image record is broken".to_string())?;
        for n in picked {
            if !shown.contains(&n) {
                // The image's capture sensitivity joins the answer's. The number is
                // in range, checked above. The two locks are independent.
                raise(ctx, ctx.numbered_images[n - 1].sensitivity);
                shown.push(n);
            }
        }
        Ok("ok".to_string())
    }
}
