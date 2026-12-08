//! R03: a request with `Turbo-Frame` gets the block of the frame, not the page.

use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn turbo_frame_request_gets_only_the_frame_block(app: TestApp) {
    // A normal request gets the whole page, layout included.
    app.get("/demo/frames?page=2")
        .await
        .assert_ok()
        .assert_header("vary", "Turbo-Frame")
        .assert_select("html")
        .assert_see_text("Page render #")
        .assert_see_text("Item 5");

    // A frame request gets the `results` block: the frame and nothing else.
    let frame = app
        .get("/demo/frames?page=2")
        .turbo_frame("results")
        .await
        .assert_ok()
        .assert_header("vary", "Turbo-Frame")
        .assert_select_count("turbo-frame#results", 1)
        .assert_see_text("Item 5")
        .assert_see_text("Page 2 of 3")
        .assert_dont_see("<html")
        .assert_dont_see_text("Page render #");
    let text = frame.text();
    assert!(
        text.trim_start()
            .starts_with(r#"<turbo-frame id="results""#),
        "{text}"
    );
    assert!(text.trim_end().ends_with("</turbo-frame>"), "{text}");

    // A frame id with no matching block falls back to the whole page.
    app.get("/demo/frames?page=2")
        .turbo_frame("sidebar")
        .await
        .assert_see("<html")
        .assert_see_text("Page render #");
}
