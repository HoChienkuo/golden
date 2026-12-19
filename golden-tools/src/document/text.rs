use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Output, file};
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec, workspace::Workspace};

const NAME: &str = "read_document";

/// Reads numbered pages, paragraphs or slides in the workspace.
pub struct ReadDocumentTool {
    workspace: Workspace,
}

impl ReadDocumentTool {
    /// Creates a reader rooted at an existing workspace directory.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            workspace: Workspace::new(root.as_ref(), NAME)?,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Arguments {
    /// Workspace-relative document path.
    path: PathBuf,
    /// First page, nonempty Word text line, or slide (1-based).
    #[schemars(range(min = 1))]
    start: Option<usize>,
    /// Last item, inclusive. Defaults to the end of the document.
    #[schemars(range(min = 1))]
    end: Option<usize>,
}

#[async_trait::async_trait]
impl Tool for ReadDocumentTool {
    fn spec(&self) -> ToolSpec {
        let formats = match (cfg!(feature = "pdf"), cfg!(feature = "office")) {
            (true, true) => "PDF, DOC, DOCX, PPT, PPTX",
            (true, false) => "PDF",
            _ => "DOC, DOCX, PPT, PPTX",
        };
        ToolSpec::builtin::<Arguments>(
            NAME,
            format!(
                "Read workspace document text ({formats}). No OCR. Resume with start=next_start when truncated."
            ),
        )
        .with_annotations(ToolAnnotations::READ_ONLY)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.run(args, read).await
    }
}

fn read(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let mut out = Output::new(NAME, args.start, args.end)?;
    let (path, ext) = file(root, &args.path, NAME)?;
    let unit = match ext.as_str() {
        #[cfg(feature = "pdf")]
        "pdf" => {
            let pdf = lopdf::Document::load(path).map_err(|e| ToolError::other(NAME, e))?;
            if pdf.is_encrypted() {
                return Err(ToolError::execution(NAME, "encrypted PDF"));
            }
            for page in out.start..=out.end.min(pdf.get_pages().len()) {
                let text = pdf
                    .extract_text(&[page as u32])
                    .map_err(|e| ToolError::other(NAME, e))?;
                if !out.push(page, Value::String(text))? {
                    break;
                }
            }
            "page"
        }
        #[cfg(feature = "office")]
        "doc" | "docx" => {
            let doc =
                office_oxide::Document::open(path).map_err(|e| ToolError::execution(NAME, e))?;
            let text = doc.plain_text();
            for (index, paragraph) in text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .take(out.end)
                .enumerate()
                .skip(out.start - 1)
            {
                if !out.push(index + 1, Value::from(paragraph))? {
                    break;
                }
            }
            "paragraph"
        }
        #[cfg(feature = "office")]
        "pptx" => {
            let doc = office_oxide::pptx::PptxDocument::open(path)
                .map_err(|e| ToolError::execution(NAME, e))?;
            for n in out.start..=out.end.min(doc.slides.len()) {
                let text = doc.slide_plain_text(n - 1).unwrap_or_default();
                if !out.push(n, Value::String(text))? {
                    break;
                }
            }
            "slide"
        }
        #[cfg(feature = "office")]
        "ppt" => {
            let doc = office_oxide::ppt::PptDocument::open(path)
                .map_err(|e| ToolError::execution(NAME, e))?;
            for n in out.start..=out.end.min(doc.slides.len()) {
                let text = doc.slides[n - 1]
                    .text_runs
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !out.push(n, Value::String(text))? {
                    break;
                }
            }
            "slide"
        }
        _ => {
            return Err(ToolError::invalid_arguments(
                NAME,
                "unsupported document format",
            ));
        }
    };
    Ok(out.finish(unit).to_string())
}
