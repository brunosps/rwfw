//! R22: the dogfood's mail. `demo.export` ends and sends `demo.export_ready`, with an absolute
//! link back to the export's page; the preview renders without sending. Since R24 the mail goes
//! from the queued listener `demo.export_ready_mail` of `ExportFinished`, in a job of its own.

use mod_demo::events::ExportFinished;
use mod_demo::export::ExportDemo;
use mod_demo::mail::ExportReady;
use rwfw_core::mail::{Address, MailState, Mailable};
use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn an_export_that_ends_sends_its_mail(app: TestApp) {
    let enqueued = app
        .jobs()
        .handle()
        .enqueue(ExportDemo {
            rows: 4,
            notify: Some(Address::parse("ana@example.com").unwrap()),
        })
        .await
        .unwrap();
    let export_id = enqueued.id().unwrap().get();
    app.jobs().drain().await.assert_all_completed();
    app.events()
        .assert_dispatched_where::<ExportFinished>(|event| {
            event.id == export_id
                && event.notify.as_ref().map(|to| to.email()) == Some("ana@example.com")
        });
    app.events()
        .assert_listener_queued("demo.export_ready_mail")
        .await;

    let mail = app.mail();
    let sent = mail.last_to("ana@example.com");
    assert_eq!(sent.mailable(), "demo.export_ready");
    assert_eq!(sent.subject(), format!("Export #{export_id} is ready"));
    let link = format!("http://localhost/demo/exports/{export_id}");
    assert_eq!(
        sent.link_containing("/demo/exports/").as_deref(),
        Some(link.as_str())
    );
    assert!(sent.text().contains(&link), "{}", sent.text());
    assert_eq!(sent.from().email(), "noreply@example.com");
    assert_eq!(mail.ledger(sent.mail_id()).await.state, MailState::Sent);
}

#[rwfw_macros::test]
async fn an_export_without_notify_sends_nothing(app: TestApp) {
    app.jobs()
        .handle()
        .enqueue(ExportDemo {
            rows: 4,
            notify: None,
        })
        .await
        .unwrap();
    app.jobs().drain().await.assert_all_completed();
    app.mail().assert_nothing_sent();
    app.mail().assert_not_queued::<ExportReady>().await;
}

#[rwfw_macros::test]
async fn the_preview_renders(app: TestApp) {
    let rendered = app.mail().render(ExportReady::preview()).await;
    assert_eq!(rendered.subject(), "Export #42 is ready");
    assert!(rendered.html().unwrap().contains("100 rows"));
}
