#![allow(unused)]

use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::notifications::{
    Channel, DatabaseMessage, Notification, NotifyContext, NotifyFailure, Recipient, Via,
    notification,
};
use serde::{Deserialize, Serialize};

macro_rules! notifications {
    ($($name:ident),*) => {
        $(
            #[derive(Serialize, Deserialize)]
            struct $name;
        )*
    };
}

notifications!(UnknownKey, BadName, RwfwPrefix, NoVia, NoToMail, NoTo, SameName);

#[notification(name = "shop.order_shipped", retries = 3)]
impl Notification for UnknownKey {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new()
    }
}

#[notification(name = "Shop.Order-Shipped")]
impl Notification for BadName {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new()
    }
}

#[notification(name = "rwfw.shipped")]
impl Notification for RwfwPrefix {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new()
    }
}

#[notification(name = "shop.no_via")]
impl Notification for NoVia {
    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Hi")
    }
}

#[notification(name = "shop.no_to_mail")]
impl Notification for NoToMail {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().database().mail()
    }

    fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
        DatabaseMessage::new("Hi")
    }
}

struct Push;

impl Channel for Push {
    const NAME: &'static str = "push";
    type Message = String;

    async fn send(
        &self,
        _ctx: &NotifyContext<'_>,
        _to: &Recipient,
        _message: String,
    ) -> Result<(), NotifyFailure> {
        Ok(())
    }
}

#[notification(name = "shop.no_to")]
impl Notification for NoTo {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new().to::<Push>()
    }
}

#[notification(name = "shop.same", renamed_from = "shop.same")]
impl Notification for SameName {
    fn via(&self, _to: &Recipient) -> Via<Self> {
        Via::new()
    }
}

#[derive(Serialize, Deserialize)]
struct Prefixed;

#[job(name = "notification:shop.order_shipped")]
impl Job for Prefixed {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

fn main() {}
