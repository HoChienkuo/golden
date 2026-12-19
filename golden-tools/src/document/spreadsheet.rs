use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Output, file};
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec, workspace::Workspace};

const NAME: &str = "read_spreadsheet";

/// Reads numbered rows from a workspace spreadsheet.
pub struct ReadSpreadsheetTool {
    workspace: Workspace,
}

impl ReadSpreadsheetTool {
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
    /// Workspace-relative spreadsheet path.
    path: PathBuf,
    /// Excel worksheet name. Defaults to the first sheet. Omit for CSV.
    sheet: Option<String>,
    /// First row (1-based, includes header).
    #[schemars(range(min = 1))]
    start_row: Option<usize>,
    /// Last row, inclusive.
    #[schemars(range(min = 1))]
    end_row: Option<usize>,
    /// Column numbers to return in order (1-based). Omit for all.
    columns: Option<Vec<usize>>,
}

#[async_trait::async_trait]
impl Tool for ReadSpreadsheetTool {
    fn spec(&self) -> ToolSpec {
        let formats = match (cfg!(feature = "csv"), cfg!(feature = "office")) {
            (true, true) => "UTF-8 CSV, XLS, XLSX, XLSM, XLSB",
            (true, false) => "UTF-8 CSV",
            _ => "XLS, XLSX, XLSM, XLSB",
        };
        ToolSpec::builtin::<Arguments>(
            NAME,
            format!(
                "Read workspace spreadsheet rows ({formats}). Resume with start_row=next_start when truncated."
            ),
        )
        .with_annotations(ToolAnnotations::READ_ONLY)
    }
    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.run(args, read).await
    }
}

fn read(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let mut out = Output::new(NAME, args.start_row, args.end_row)?;
    let (path, ext) = file(root, &args.path, NAME)?;
    let columns = args.columns.as_deref();
    if columns.is_some_and(|c| {
        c.is_empty()
            || c.len() > 16384
            || c.contains(&0)
            || c.iter().collect::<std::collections::HashSet<_>>().len() != c.len()
    }) {
        return Err(ToolError::invalid_arguments(
            NAME,
            "select 1 to 16384 distinct positive column numbers",
        ));
    }
    let select = |row: Vec<String>| match columns {
        Some(cols) => Value::Array(
            cols.iter()
                .map(|&n| {
                    row.get(n - 1)
                        .map_or(Value::Null, |v| Value::from(v.as_str()))
                })
                .collect(),
        ),
        None => json!(row),
    };
    match ext.as_str() {
        #[cfg(feature = "csv")]
        "csv" => {
            if args.sheet.is_some() {
                return Err(ToolError::invalid_arguments(NAME, "CSV has no worksheets"));
            }
            let mut reader = csv::ReaderBuilder::new()
                .has_headers(false)
                .flexible(true)
                .from_path(path)
                .map_err(|e| ToolError::other(NAME, e))?;
            for (i, record) in reader
                .records()
                .take(out.end)
                .enumerate()
                .skip(out.start - 1)
            {
                let row = record.map_err(|e| ToolError::other(NAME, e))?;
                if !out.push(i + 1, select(row.iter().map(str::to_owned).collect()))? {
                    break;
                }
            }
            Ok(out.finish("row").to_string())
        }
        #[cfg(feature = "office")]
        "xlsx" | "xlsm" | "xlsb" => {
            let book = office_oxide::xlsx::XlsxDocument::open(path)
                .map_err(|e| ToolError::execution(NAME, e))?;
            let sheets: Vec<_> = book.worksheets.iter().map(|s| s.name.as_str()).collect();
            let index = sheet_index(&sheets, args.sheet.as_deref())?;
            for row in &book.worksheets[index].rows {
                let number = row.index as usize;
                if !(out.start..=out.end).contains(&number) {
                    continue;
                }
                let mut values = Vec::new();
                for cell in &row.cells {
                    let col = cell.reference.col as usize;
                    if col >= 16384 {
                        return Err(ToolError::execution(NAME, "invalid Excel column"));
                    }
                    if values.len() <= col {
                        values.resize(col + 1, String::new());
                    }
                    values[col] = book.format_cell_value(cell);
                }
                if !out.push(number, select(values))? {
                    break;
                }
            }
            Ok(finish_sheet(out, &sheets, index))
        }
        #[cfg(feature = "office")]
        "xls" => {
            let book = office_oxide::xls::XlsDocument::open(path)
                .map_err(|e| ToolError::execution(NAME, e))?;
            let sheets: Vec<_> = book.sheets.iter().map(|s| s.name.as_str()).collect();
            let index = sheet_index(&sheets, args.sheet.as_deref())?;
            let sheet = &book.sheets[index];
            for n in out.start..=out.end.min(sheet.rows.len()) {
                let values = (0..sheet.rows[n - 1].len())
                    .map(|c| {
                        sheet
                            .display_text(n - 1, c)
                            .unwrap_or_default()
                            .into_owned()
                    })
                    .collect();
                if !out.push(n, select(values))? {
                    break;
                }
            }
            Ok(finish_sheet(out, &sheets, index))
        }
        _ => Err(ToolError::invalid_arguments(
            NAME,
            "unsupported spreadsheet format",
        )),
    }
}

#[cfg(feature = "office")]
fn sheet_index(sheets: &[&str], name: Option<&str>) -> Result<usize, ToolError> {
    sheets
        .iter()
        .position(|&s| name.is_none_or(|n| s == n))
        .ok_or_else(|| ToolError::invalid_arguments(NAME, "worksheet not found"))
}

#[cfg(feature = "office")]
fn finish_sheet(out: Output, sheets: &[&str], index: usize) -> String {
    let mut result = out.finish("row");
    result["sheet"] = json!(sheets[index]);
    result["sheets"] = json!(sheets.iter().take(200).collect::<Vec<_>>());
    result.to_string()
}
