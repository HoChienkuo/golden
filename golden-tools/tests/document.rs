#![cfg(any(feature = "pdf", feature = "csv", feature = "office"))]

use golden_tools::Tool;
use serde_json::{Value, json};

async fn read(tool: &impl Tool, args: Value) -> Value {
    serde_json::from_str(&tool.call(args).await.unwrap()).unwrap()
}

#[cfg(feature = "csv")]
#[tokio::test]
async fn csv_preserves_records_and_checks_ranges() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.CSV"), "a,b,c\n1,\"two,\nlines\",三\n").unwrap();
    let tool = golden_tools::ReadSpreadsheetTool::new(dir.path()).unwrap();
    let result = read(
        &tool,
        json!({"path":"data.CSV","start_row":2,"columns":[3,2]}),
    )
    .await;
    assert_eq!(
        result["items"],
        json!([{"number":2,"content":["三","two,\nlines"]}])
    );
    for args in [
        json!({"path":"data.CSV","columns":[0]}),
        json!({"path":"data.CSV","start_row":2,"end_row":1}),
        json!({"path":"data.CSV","sheet":"x"}),
    ] {
        assert!(tool.call(args).await.is_err());
    }
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let restricted = golden_tools::ReadSpreadsheetTool::new(sub).unwrap();
    assert!(
        restricted
            .call(json!({"path":"../data.CSV"}))
            .await
            .is_err()
    );
}

#[cfg(feature = "csv")]
#[tokio::test]
async fn csv_resumes_at_first_omitted_record() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.csv"), "x\n".repeat(201)).unwrap();
    let tool = golden_tools::ReadSpreadsheetTool::new(dir.path()).unwrap();
    let result = read(&tool, json!({"path":"data.csv"})).await;
    assert_eq!(result["next_start"], 201);
    let last = read(
        &tool,
        json!({"path":"data.csv","start_row":result["next_start"]}),
    )
    .await;
    assert_eq!(last["items"][0]["number"], 201);
    assert_eq!(last["truncated"], false);
}

#[cfg(feature = "office")]
#[tokio::test]
async fn office_ranges() {
    use office_oxide::{
        create::create_from_markdown, format::DocumentFormat, pptx::write::PptxWriter,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    create_from_markdown("First\n\n第二段", DocumentFormat::Docx, root.join("a.docx")).unwrap();
    let tool = golden_tools::ReadDocumentTool::new(root).unwrap();
    let result = read(&tool, json!({"path":"a.docx","start":2,"end":2})).await;
    assert_eq!(result["items"][0]["content"], "第二段");
    let mut ppt = PptxWriter::new();
    ppt.add_slide().add_text("First");
    ppt.add_slide().add_text("Second");
    ppt.save(root.join("a.pptx")).unwrap();
    let result = read(&tool, json!({"path":"a.pptx","start":2})).await;
    assert_eq!(
        result["items"][0]["content"].as_str().unwrap().trim(),
        "Second"
    );
    create_from_markdown(
        "| A | B | C |\n|---|---|---|\n| x | | z |",
        DocumentFormat::Xlsx,
        root.join("a.xlsx"),
    )
    .unwrap();
    let tool = golden_tools::ReadSpreadsheetTool::new(root).unwrap();
    let result = read(
        &tool,
        json!({"path":"a.xlsx","start_row":2,"columns":[3,1]}),
    )
    .await;
    assert_eq!(result["items"][0]["content"], json!(["z", "x"]), "{result}");
    assert!(
        tool.call(json!({"path":"a.xlsx","sheet":"missing"}))
            .await
            .is_err()
    );
}

#[cfg(feature = "pdf")]
#[tokio::test]
async fn pdf_page_range() {
    use lopdf::{Document, Stream, dictionary};
    let dir = tempfile::tempdir().unwrap();
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let mut kids = vec![];
    for text in ["First", "Second"] {
        let stream = doc.add_object(Stream::new(
            dictionary! {},
            format!("BT /F1 12 Tf ({text}) Tj ET").into_bytes(),
        ));
        let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},"Contents"=>stream});
        kids.push(page.into());
    }
    doc.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>lopdf::Object::Array(kids),"Count"=>2}.into(),
    );
    let root = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    doc.trailer.set("Root", root);
    doc.save(dir.path().join("a.pdf")).unwrap();
    let tool = golden_tools::ReadDocumentTool::new(dir.path()).unwrap();
    let result = read(&tool, json!({"path":"a.pdf","start":2,"end":2})).await;
    assert_eq!(
        result["items"][0]["content"].as_str().unwrap().trim(),
        "Second"
    );
}
