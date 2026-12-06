mod common;

use common::TestApp;

#[tokio::test]
async fn turbo_frame_request_gets_only_the_frame_block() {
    let Some(app) = TestApp::spawn().await else {
        eprintln!("skipping frames test: database unavailable");
        return;
    };

    // A normal request gets the whole page, layout included.
    let page = app.get("/demo/frames?page=2").send().await.unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    assert_eq!(page.headers()["vary"], "Turbo-Frame");
    let page = page.text().await.unwrap();
    assert!(page.contains("<html"), "{page}");
    assert!(page.contains("Page render #"));
    assert!(page.contains("Item 5"));

    // A frame request gets the `results` block: the frame and nothing else.
    let frame = app
        .get("/demo/frames?page=2")
        .header("Turbo-Frame", "results")
        .send()
        .await
        .unwrap();
    assert_eq!(frame.status(), reqwest::StatusCode::OK);
    assert_eq!(frame.headers()["vary"], "Turbo-Frame");
    let frame = frame.text().await.unwrap();
    assert!(
        frame
            .trim_start()
            .starts_with(r#"<turbo-frame id="results""#),
        "{frame}"
    );
    assert!(frame.trim_end().ends_with("</turbo-frame>"), "{frame}");
    assert!(frame.contains("Item 5") && frame.contains("Page 2 of 3"));
    assert!(!frame.contains("<html") && !frame.contains("Page render #"));

    // A frame id with no matching block falls back to the whole page.
    let other = app
        .get("/demo/frames?page=2")
        .header("Turbo-Frame", "sidebar")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(other.contains("<html") && other.contains("Page render #"));
}
