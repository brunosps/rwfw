//! R38: the texts of the app's layouts and of the `demo`, `home` and `blog` modules come from
//! their catalogs. With `app.locale: pt-BR` the pages, the mail and the errors are in
//! Portuguese; without it they are the English ones, which the other tests read.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_demo::export::ExportDemo;
use mod_demo::notifications::ExportReadyNotice;
use rwfw_core::i18n::testing::assert_catalog_complete;
use rwfw_core::notifications::Recipient;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, UserFactory};

async fn portuguese() -> TestApp {
    TestApp::builder()
        .config("app.locale", "pt-BR")
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

#[rwfw_macros::test]
async fn every_text_is_in_both_locales(app: TestApp) {
    assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
}

#[rwfw_macros::test]
async fn without_a_locale_the_lazy_component_speaks_english(app: TestApp) {
    app.get("/demo/lazy")
        .await
        .assert_ok()
        .assert_see("Could not load this section.");
}

#[rwfw_macros::test(app = portuguese)]
async fn a_page_of_the_app_layout_is_in_portuguese(app: TestApp) {
    app.get("/home")
        .await
        .assert_ok()
        .assert_see_text("Boas-vindas ao RWFW")
        .assert_see_text("Espaço de trabalho modular")
        .assert_see_text("Navegação")
        .assert_see_text("Entrar");
    app.sign_in_admin().await;
    app.get("/home")
        .await
        .assert_select(r#"button[title="Sair"]"#);
}

#[rwfw_macros::test(app = portuguese)]
async fn a_page_of_the_auth_layout_is_in_portuguese(app: TestApp) {
    app.get("/auth/login")
        .await
        .assert_ok()
        .assert_see_text("Boas-vindas a")
        .assert_see_text("Um lugar calmo e bem cuidado");
}

/// A text that is missing is a 500 under the harness, so each page that opens has all of its own.
#[rwfw_macros::test(app = portuguese)]
async fn the_pages_of_the_demo_are_in_portuguese(app: TestApp) {
    for (path, text) in [
        ("/demo/counter", "Contador reativo"),
        ("/demo/frames", "A paginação acontece dentro do frame."),
        ("/demo/refresh", "Atualização por morph"),
        ("/demo/report", "Uma página cara."),
        ("/demo/lazy", "Partes adiadas"),
        ("/demo/lazy/stats", "depois de uma consulta lenta."),
        ("/demo/lazy/below", "Carregado quando apareceu na tela"),
        ("/demo/poll", "Começar uma exportação"),
        ("/demo/batch", "Cadeias, lotes e passos"),
        ("/demo/devices", "Nenhum dispositivo ainda."),
        ("/demo/files", "O storage está desligado"),
        ("/blog/posts", "Os posts são públicos."),
    ] {
        app.get(path).await.assert_ok().assert_see_text(text);
    }
    app.get("/demo/lazy")
        .await
        .assert_see("Não foi possível carregar esta seção.");

    app.sign_in_admin().await;
    app.get("/demo/notifications")
        .await
        .assert_ok()
        .assert_see_text("Uma exportação que você pediu está pronta")
        .assert_see_text("Sino");
    app.post("/demo/devices")
        .form(&[("name", "kiosk")])
        .await
        .assert_ok()
        .assert_see("Token de <strong>kiosk</strong>, mostrado uma única vez")
        .assert_see_text("máquina: desconhecida");
    app.post("/demo/batch/chain").form(&[("ms", "0")]).await;
    app.get("/demo/batch?run=1")
        .await
        .assert_ok()
        .assert_see_text("Execução nº 1, uma cadeia:");

    app.get("/blog/posts/create")
        .await
        .assert_ok()
        .assert_see_text("Novo post")
        .assert_see_text("Conteúdo");
    app.post("/blog/posts")
        .from("/blog/posts/create")
        .form(&[("title", ""), ("body", "short")])
        .await
        .assert_redirect("/blog/posts/create");
    app.get("/blog/posts/create")
        .await
        .assert_see_text("Informe o título")
        .assert_see_text("O conteúdo precisa ter pelo menos 10 caracteres");
}

/// Why a button is not there: the framework's sentence for the role, the module's for the cut.
#[rwfw_macros::test(app = portuguese)]
async fn the_projects_say_why_not_in_portuguese(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;
    app.get("/demo/projects")
        .await
        .assert_ok()
        .assert_see_text("Você não tem papel em nenhum projeto.");
    app.post("/demo/projects/sample").await;
    app.get("/demo/projects")
        .await
        .assert_ok()
        .assert_see_text("Autorização por recurso")
        .assert_see_text("Você não tem permissão para isto.")
        .assert_see_text("O projeto está arquivado.");

    let id: i64 = sql!("SELECT id FROM demo_projects WHERE name = 'Archived'")
        .one(app.db())
        .await
        .unwrap()
        .try_get("", "id")
        .unwrap();
    app.get(&format!("/demo/projects/{id}"))
        .await
        .assert_ok()
        .assert_select_text("#archive-why", "Arquivar: O projeto está arquivado.");
    let refused = app
        .post(&format!("/demo/projects/{id}/publish"))
        .accept_json()
        .await
        .assert_status(409);
    assert_eq!(refused.json_value()["error"], "O projeto está arquivado.");
    assert_eq!(refused.json_value()["code"], "project_archived");
}

#[rwfw_macros::test(app = portuguese)]
async fn the_mail_of_an_export_is_in_portuguese(app: TestApp) {
    let user = UserFactory::new()
        .email("ana@example.com")
        .create(&app)
        .await;
    app.sign_in(user.id).await;
    app.post("/demo/export").await;
    app.jobs().drain().await.assert_all_completed();

    let mail = app.mail().last_to("ana@example.com");
    let subject = mail.subject();
    assert!(
        subject.starts_with("A exportação nº ") && subject.ends_with(" está pronta"),
        "{subject}"
    );
    app.notifications()
        .assert_stored(user.id, |row| row.title == subject)
        .await;
}

/// The job keeps the language of who asked: an app in English tells a reader of Portuguese in
/// Portuguese, in the bell and by mail.
#[rwfw_macros::test]
async fn an_export_ends_in_the_language_of_who_asked(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    let id = app
        .jobs()
        .handle()
        .enqueue(ExportDemo {
            rows: 4,
            user: Some(user.id),
            notify: None,
            locale: Some("pt-BR".into()),
        })
        .await
        .unwrap()
        .id()
        .unwrap()
        .get();
    app.jobs().drain().await.assert_all_completed();

    let ready = format!("A exportação nº {id} está pronta");
    app.notifications()
        .assert_stored(user.id, |row| {
            row.title == ready && row.body.as_deref() == Some("4 linhas")
        })
        .await;
    let mail = app.mail().last_to(&user.email);
    assert_eq!(mail.subject(), ready);
    assert!(mail.text().contains("4 linhas"), "{}", mail.text());
}

/// `app.notifications().render(..)` speaks the language the send would.
#[rwfw_macros::test]
async fn a_rendered_notification_speaks_to_its_recipient(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    for (to, title) in [
        (Recipient::user(user.id), "Export #7 is ready"),
        (
            Recipient::user(user.id).locale("pt-BR"),
            "A exportação nº 7 está pronta",
        ),
    ] {
        let notice = ExportReadyNotice {
            export_id: 7,
            rows: 3,
        };
        let rendered = app.notifications().render(notice, to).await;
        assert_eq!(rendered.database.expect("a row").title, title);
        assert_eq!(rendered.mail.expect("a mail").subject(), title);
    }
}
