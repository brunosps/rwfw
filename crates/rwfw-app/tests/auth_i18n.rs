//! R38: the texts of mod-auth come from its catalogs. With `app.locale: pt-BR` the pages, the
//! mails, their subjects, the flashes and the errors are in Portuguese; without it they are the
//! English ones, which the other `auth_*.rs` tests read.
//!
//! SQLite by default; Postgres with `RWFW_TEST_DATABASE_URL`.

use mod_auth::jobs::{LinkRequest, Request};
use mod_auth::mail::{
    AccountExists, EmailChange, EmailChangeRequested, EmailChanged, EmailConfirmation, Exists,
    Invite, PasswordChanged, PasswordReset, SsoOnly,
};
use rwfw_core::i18n::testing::assert_catalog_complete;
use rwfw_core::mail::Mailable;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestUser, UserFactory};

const PASSWORD: &str = "supersecret123";
const IP: &str = "198.51.100.4";
const OLD: &str = "ana@example.com";
const NEW: &str = "ana.new@example.org";

async fn boot_with(builder: TestAppBuilder) -> TestApp {
    builder
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

/// Every page and every mail of mod-auth on, in Portuguese.
async fn portuguese() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("app.locale", "pt-BR")
            .config("auth.password_reset", true)
            .config("auth.email_change", true)
            .config("auth.email_confirmation", "optional"),
    )
    .await
}

/// The same without the password reset: the mails that send to the administrator instead.
async fn portuguese_without_reset() -> TestApp {
    boot_with(TestApp::builder().config("app.locale", "pt-BR")).await
}

async fn ana(app: &TestApp) -> TestUser {
    UserFactory::new()
        .name("Ana")
        .email(OLD)
        .password(PASSWORD)
        .create(app)
        .await
}

fn link_in(app: &TestApp, email: &str, fragment: &str) -> String {
    let link = app
        .mail()
        .last_to(email)
        .link_containing(fragment)
        .unwrap_or_else(|| panic!("no link with {fragment} in the mail to {email}"));
    link.strip_prefix("http://localhost")
        .unwrap_or(&link)
        .to_string()
}

#[rwfw_macros::test]
async fn every_text_of_the_module_is_in_both_locales(app: TestApp) {
    assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
}

#[rwfw_macros::test(app = portuguese)]
async fn every_page_is_in_portuguese(app: TestApp) {
    let user = ana(&app).await;

    app.get("/auth/login")
        .await
        .assert_ok()
        .assert_see_text("Informe seus dados para acessar sua conta.")
        .assert_see_text("Esqueceu a senha?")
        .assert_see_text("Ainda não tem conta?");
    app.get("/auth/register")
        .await
        .assert_ok()
        .assert_see_text("Só alguns dados para você começar.")
        .assert_see_text("Confirme a senha");
    app.get("/auth/password/forgot")
        .await
        .assert_ok()
        .assert_see_text("Informe o e-mail da sua conta");
    app.get("/auth/password/reset/not-a-token")
        .await
        .assert_not_found()
        .assert_see_text("Este link é inválido ou já expirou.")
        .assert_see_text("Pedir outro link");
    app.get("/auth/email/sent")
        .await
        .assert_ok()
        .assert_see_text("Abra o link que enviamos para continuar.");

    // The page of a new password, from the link of the mail.
    app.post("/auth/password/forgot")
        .from_ip(IP)
        .from("/auth/password/forgot")
        .form(&[("email", OLD)])
        .await;
    app.jobs().drain().await.assert_all_completed();
    let reset = link_in(&app, OLD, "/auth/password/reset/");
    app.get(&reset)
        .await
        .assert_ok()
        .assert_see_text("Escolha uma senha com pelo menos 8 caracteres.");

    // A sign-up: the account is made without the mark, and its link asks for the password.
    app.post("/auth/register")
        .from_ip(IP)
        .from("/auth/register")
        .form(&[
            ("name", "Bea"),
            ("email", "bea@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", PASSWORD),
        ])
        .await
        .assert_redirect("/auth/email/sent");
    app.jobs().drain().await.assert_all_completed();
    let confirm = link_in(&app, "bea@example.com", "/auth/email/confirm/");
    app.get(&confirm)
        .await
        .assert_ok()
        .assert_see_text("Digite sua senha para confirmar este e-mail e entrar.");
    let bea = rwfw_core::auth::find_user_id_by_email_key(app.db(), "bea@example.com")
        .await
        .unwrap()
        .expect("the account of the sign-up");
    app.sign_in(bea).await;
    app.get("/auth/email/pending")
        .await
        .assert_ok()
        .assert_see_text("Enviamos um link para b***@");
    app.sign_out().await;

    // The change of email: the form, the link to the new address and the undo.
    app.sign_in(user.id).await;
    app.get("/auth/email/change")
        .await
        .assert_ok()
        .assert_see_text("Vamos enviar um link para o novo endereço");
    app.post("/auth/email/change")
        .from_ip(IP)
        .from("/auth/email/change")
        .form(&[("email", NEW), ("password", PASSWORD)])
        .await
        .assert_flash(
            "success",
            "Enviamos um link para o novo endereço. A troca acontece quando você abrir o link.",
        );
    app.jobs().drain().await.assert_all_completed();
    let change = link_in(&app, NEW, "/auth/email/change/");
    app.get(&change)
        .await
        .assert_ok()
        .assert_see_text("Você passará a entrar na sua conta com a***@example.org.");
    app.post(&change)
        .await
        .assert_redirect("/home")
        .assert_flash("success", &format!("Seu e-mail agora é {NEW}."));
    app.jobs().drain().await.assert_all_completed();
    let revert = link_in(&app, OLD, "/auth/email/revert/");
    app.get(&revert)
        .await
        .assert_ok()
        .assert_see_text("Desfazer a troca do e-mail da sua conta para a***@example.org?");
}

/// The subject, and what the HTML and the text parts both say.
#[track_caller]
fn says(mail: &rwfw_core::mail::SentMail, subject: &str, sentences: &[&str]) {
    assert_eq!(mail.subject(), subject);
    let html = mail.html().expect("an HTML part");
    for sentence in sentences {
        assert!(html.contains(sentence), "{sentence:?} not in {html}");
        assert!(
            mail.text().contains(sentence),
            "{sentence:?} not in {}",
            mail.text()
        );
    }
}

#[rwfw_macros::test(app = portuguese)]
async fn every_mail_and_its_subject_are_in_portuguese(app: TestApp) {
    let mail = app.mail();

    says(
        &mail.render(PasswordReset::preview()).await,
        "Redefina sua senha",
        &[
            "Recebemos um pedido para redefinir a senha da conta deste e-mail.",
            "Ele vale por 60 minutos",
            "Se você não fez esse pedido, ignore este e-mail: sua senha continua a mesma.",
        ],
    );
    let mut first = PasswordReset::preview();
    first.set = true;
    says(
        &mail.render(first).await,
        "Crie sua senha",
        &["Recebemos um pedido para criar uma senha para a conta deste e-mail."],
    );

    let sso = SsoOnly {
        providers: vec!["Google".to_string(), "GitHub".to_string()],
        ..SsoOnly::preview()
    };
    says(
        &mail.render(sso).await,
        "Como você entra na sua conta",
        &["Essa conta não tem senha: você entra com Google ou GitHub."],
    );

    says(
        &mail.render(PasswordChanged::preview()).await,
        "Sua senha foi alterada",
        &["Se não foi você, redefina sua senha agora:"],
    );

    says(
        &mail.render(Invite::preview()).await,
        "Crie sua senha",
        &[
            "Olá, Ana. Criamos uma conta para você em",
            "O link vale por 3 dias",
        ],
    );

    says(
        &mail.render(EmailConfirmation::preview()).await,
        "Conclua seu cadastro",
        &["digite a senha escolhida no cadastro. Ele vale por 24 horas"],
    );
    let mut confirm = EmailConfirmation::preview();
    confirm.signup = false;
    says(
        &mail.render(confirm).await,
        "Confirme seu e-mail",
        &["Para confirmar que este e-mail é seu, abra este link."],
    );

    says(
        &mail.render(AccountExists::preview()).await,
        "Você já tem uma conta",
        &[
            "Alguém tentou se cadastrar em",
            "Ele já tem uma conta, então nada mudou.",
            "Esqueceu a senha?",
            "Se não foi você, ignore este e-mail.",
        ],
    );
    let sso = AccountExists {
        reason: Exists::EmailChange,
        has_password: false,
        providers: vec!["Google".to_string()],
        ..AccountExists::preview()
    };
    says(
        &mail.render(sso).await,
        "Você já tem uma conta",
        &[
            "Alguém pediu para mudar o e-mail de outra conta em",
            "Você entra na sua conta com Google.",
        ],
    );

    says(
        &mail.render(EmailChange::preview()).await,
        "Confirme seu novo e-mail",
        &[
            "Alguém pediu para usar este e-mail em uma conta de",
            "Ele vale por 24 horas",
        ],
    );

    says(
        &mail.render(EmailChangeRequested::preview()).await,
        "Pediram a troca do seu e-mail",
        &["para n***@example.org.", "isso cancela a troca."],
    );

    says(
        &mail.render(EmailChanged::preview()).await,
        "Seu e-mail foi alterado",
        &["agora é n***@example.org.", "O link vale por 7 dias"],
    );
    let later = EmailChanged {
        token: None,
        expires_at: None,
        ..EmailChanged::preview()
    };
    says(
        &mail.render(later).await,
        "Seu e-mail foi alterado",
        &["use o link para desfazer que está no primeiro e-mail sobre essa troca."],
    );
}

#[rwfw_macros::test(app = portuguese_without_reset)]
async fn the_mails_without_a_reset_send_to_the_administrator_in_portuguese(app: TestApp) {
    let mail = app.mail();
    says(
        &mail.render(PasswordChanged::preview()).await,
        "Sua senha foi alterada",
        &["fale agora com o administrador do app."],
    );
    says(
        &mail.render(EmailChangeRequested::preview()).await,
        "Pediram a troca do seu e-mail",
        &["ou fale com o administrador do app."],
    );
}

#[rwfw_macros::test(app = portuguese)]
async fn a_flash_a_validation_error_and_a_limit_are_in_portuguese(app: TestApp) {
    ana(&app).await;
    app.freeze();

    app.post("/auth/password/forgot")
        .from_ip(IP)
        .from("/auth/password/forgot")
        .form(&[("email", OLD)])
        .await
        .assert_flash(
            "success",
            "Se houver uma conta com este e-mail, enviamos um link para redefinir a senha. O \
             link vale por 60 minutos.",
        );

    // A rule of the form.
    app.post("/auth/register")
        .from_ip(IP)
        .from("/auth/register")
        .form(&[
            ("name", "Bea"),
            ("email", "bea@example.com"),
            ("password", PASSWORD),
            ("password_confirmation", "another-password"),
        ])
        .await
        .assert_redirect("/auth/register")
        .assert_errors(&["password_confirmation"])
        .follow()
        .await
        .assert_see_text("As senhas não são iguais");

    // A refusal of the use case, five times, then the limit.
    let sign_in = || {
        app.post("/auth/login")
            .from_ip(IP)
            .from("/auth/login")
            .form(&[("email", OLD), ("password", "wrong-password-1")])
    };
    for _ in 0..5 {
        sign_in()
            .await
            .assert_redirect("/auth/login")
            .follow()
            .await
            .assert_see_text("E-mail ou senha incorretos");
    }
    sign_in()
        .await
        .assert_redirect("/auth/login")
        .follow()
        .await
        .assert_see_text("Muitas tentativas de login. Tente de novo em 3 minutos.");
}

/// English, with the mails of a link on.
async fn english_with_links() -> TestApp {
    boot_with(
        TestApp::builder()
            .config("auth.password_reset", true)
            .config("auth.email_confirmation", "optional"),
    )
    .await
}

/// Queue `request` as a request in Portuguese does, and run it.
async fn asked_in_portuguese(app: &TestApp, request: Request) {
    app.state()
        .locale_for("pt-br")
        .scope(async {
            let job = LinkRequest::new(app.config(), request);
            assert_eq!(job.locale.as_deref(), Some("pt-BR"));
            app.jobs().handle().enqueue(job).await.unwrap();
        })
        .await;
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test(app = english_with_links)]
async fn a_mail_of_a_link_takes_the_language_of_who_asked(app: TestApp) {
    ana(&app).await;
    asked_in_portuguese(
        &app,
        Request::PasswordReset {
            email: OLD.into(),
            support: false,
        },
    )
    .await;
    assert_eq!(app.mail().last_to(OLD).subject(), "Redefina sua senha");
    // This one tells the owner of the address of somebody else's sign-up: the app's language.
    asked_in_portuguese(
        &app,
        Request::Signup {
            email: OLD.into(),
            name: "Bea".into(),
            password_hash: "x".into(),
        },
    )
    .await;
    assert_eq!(
        app.mail().last_to(OLD).subject(),
        "You already have an account"
    );
}

#[rwfw_macros::test(app = english_with_links)]
async fn a_link_request_queued_before_the_locale_is_still_read(app: TestApp) {
    let job: LinkRequest = serde_json::from_value(serde_json::json!({
        "key": "k",
        "request": { "purpose": "password_reset", "email": OLD },
    }))
    .unwrap();
    assert_eq!(job.locale, None);
    ana(&app).await;
    app.jobs().handle().enqueue(job).await.unwrap();
    app.jobs().drain().await.assert_all_completed();
    assert_eq!(app.mail().last_to(OLD).subject(), "Reset your password");
}

/// The sentences of the limits in English, as mod-auth has always written them.
#[rwfw_macros::test]
async fn the_sentences_of_a_limit_in_english(app: TestApp) {
    let en = app.state().default_locale();
    for (n, unit, expected) in [
        (1, "second", "1 second"),
        (59, "second", "59 seconds"),
        (1, "minute", "1 minute"),
        (12, "minute", "12 minutes"),
    ] {
        assert_eq!(en.t_n(&format!("auth.duration.{unit}"), n, &[]), expected);
    }
    for (kind, noun, title) in [
        ("sign_in", "sign-in attempts", "Sign-in"),
        ("sign_up", "sign-up attempts", "Sign-up"),
        ("reset", "reset requests", "Password reset"),
        ("new_password", "password attempts", "Password reset"),
        ("confirm", "confirmation attempts", "Email confirmation"),
        ("resend", "link requests", "Sending links"),
        ("change", "email change requests", "Changing the email"),
        ("revert", "undo attempts", "Undoing the change"),
    ] {
        let key = |form: &str| format!("auth.limits.{kind}.{form}");
        assert_eq!(
            en.t_with(&key("wait"), &[("wait", &"3 minutes")]),
            format!("Too many {noun}. Try again in 3 minutes.")
        );
        assert_eq!(en.t(&key("no_wait")), format!("Too many {noun}."));
        assert_eq!(
            en.t(&key("unavailable")),
            format!("{title} is temporarily unavailable. Try again in a moment.")
        );
    }
}
