#![allow(unused)]

use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable,
};
use serde::{Deserialize, Serialize};

macro_rules! mails {
    ($($name:ident),*) => {
        $(
            #[derive(Serialize, Deserialize)]
            struct $name {
                to: Address,
            }
        )*
    };
}

mails!(UnknownKey, BadName, RwfwPrefix, BadUncertain, BadDuration, BadTemplate, NoPreview, BadWhen);

macro_rules! body {
    () => {
        fn envelope(&self) -> Envelope {
            Envelope::to(self.to.clone()).subject("Hi")
        }

        async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
            Ok(context! {})
        }

        fn preview() -> Self {
            Self { to: Address::parse("ana@example.com").unwrap() }
        }
    };
}

#[mailable(name = "billing.receipt", retries = 3)]
impl Mailable for UnknownKey {
    body!();
}

#[mailable(name = "Billing Receipt")]
impl Mailable for BadName {
    body!();
}

#[mailable(name = "rwfw.receipt")]
impl Mailable for RwfwPrefix {
    body!();
}

#[mailable(name = "billing.receipt", on_uncertain = "maybe")]
impl Mailable for BadUncertain {
    body!();
}

#[mailable(name = "billing.receipt", timeout = "5 minutes")]
impl Mailable for BadDuration {
    body!();
}

#[mailable(name = "billing.receipt", template = "billing/mail/receipt.html.j2")]
impl Mailable for BadTemplate {
    body!();
}

#[mailable(name = "billing.receipt")]
impl Mailable for NoPreview {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Hi")
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! {})
    }
}

#[mailable(name = "billing.receipt", when = "billing_on")]
impl Mailable for BadWhen {
    body!();
}

#[derive(Serialize, Deserialize)]
struct Pretender;

#[job(name = "mail:billing.receipt")]
impl Job for Pretender {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

fn main() {}
