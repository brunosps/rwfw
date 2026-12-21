//! The job types the binary links, registered through `inventory` by `#[job]` and
//! [`register!`](crate::jobs::register), and the boot's checks of their names.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::pin::Pin;

use super::{DEAD_HOOK, Failure, Job, JobContext, JobError, JobOptions};
use crate::config::{AppConfig, JobsConfig};

pub(crate) type JobFuture = Pin<Box<dyn Future<Output = Result<(), JobError>> + Send>>;
type RunFn = fn(serde_json::Value, JobContext) -> Result<JobFuture, serde_json::Error>;
type OnDeadFn = fn(serde_json::Value, JobContext, Failure) -> Result<JobFuture, serde_json::Error>;
type KeyFn = fn(serde_json::Value) -> Result<Option<String>, serde_json::Error>;

/// One job type in the binary. `#[job]` and `register!` make it; it is not for other use.
#[doc(hidden)]
pub struct JobRegistration {
    pub(crate) name: &'static str,
    pub(crate) type_name: &'static str,
    pub(crate) module_path: &'static str,
    pub(crate) has_on_dead: bool,
    pub(crate) options: fn() -> JobOptions,
    pub(crate) run: RunFn,
    pub(crate) on_dead: OnDeadFn,
    /// [`Job::key`] of the args: the enqueue by name (the scheduler, `schedule:run`).
    pub(crate) key: KeyFn,
    /// The job of a Mailable (`mail:<name>`), which `#[mailable]` registers: only these may
    /// use the `mail:` prefix.
    pub(crate) mailable: bool,
    /// The job of a queued listener (`listener:<name>`), which `#[listener(queued)]`
    /// registers: only these may use the `listener:` prefix.
    pub(crate) listener: bool,
    /// The job of a notification (`notification:<name>`, or the name it was renamed from),
    /// which `#[notification]` registers: only these may use the `notification:` prefix.
    pub(crate) notification: bool,
    /// [`Job::WHEN`]: whether the type is on in an app.
    pub(crate) when: Option<fn(&crate::config::AppConfig) -> bool>,
}

impl JobRegistration {
    pub const fn new<J: Job>(type_name: &'static str, module_path: &'static str) -> Self {
        Self {
            name: J::NAME,
            type_name,
            module_path,
            has_on_dead: J::HAS_ON_DEAD,
            options: J::options,
            run: run_erased::<J>,
            on_dead: on_dead_erased::<J>,
            key: key_erased::<J>,
            mailable: false,
            listener: false,
            notification: false,
            when: J::WHEN,
        }
    }

    /// The job of a Mailable: `#[mailable]` registers `MailJob<T>` with it.
    pub const fn mailable<J: Job>(type_name: &'static str, module_path: &'static str) -> Self {
        let mut registration = Self::new::<J>(type_name, module_path);
        registration.mailable = true;
        registration
    }

    /// The job of a queued listener, `listener:<name>`: `#[listener(queued)]` registers it.
    pub const fn listener<J: Job>(type_name: &'static str, module_path: &'static str) -> Self {
        let mut registration = Self::new::<J>(type_name, module_path);
        registration.listener = true;
        registration
    }

    /// The job of a notification, `notification:<name>`: `#[notification]` registers it.
    pub const fn notification<J: Job>(type_name: &'static str, module_path: &'static str) -> Self {
        let mut registration = Self::new::<J>(type_name, module_path);
        registration.notification = true;
        registration
    }

    /// The same job under the name a renamed notification had (`renamed_from`): the jobs
    /// enqueued before the deploy run.
    pub const fn notification_renamed<J: Job>(
        name: &'static str,
        type_name: &'static str,
        module_path: &'static str,
    ) -> Self {
        let mut registration = Self::notification::<J>(type_name, module_path);
        registration.name = name;
        registration
    }
}

inventory::collect!(JobRegistration);

fn run_erased<J: Job>(
    args: serde_json::Value,
    ctx: JobContext,
) -> Result<JobFuture, serde_json::Error> {
    let job: J = serde_json::from_value(args)?;
    Ok(Box::pin(job.run(ctx)))
}

fn key_erased<J: Job>(args: serde_json::Value) -> Result<Option<String>, serde_json::Error> {
    let job: J = serde_json::from_value(args)?;
    Ok(job.key())
}

fn on_dead_erased<J: Job>(
    args: serde_json::Value,
    ctx: JobContext,
    failure: Failure,
) -> Result<JobFuture, serde_json::Error> {
    let job: J = serde_json::from_value(args)?;
    Ok(Box::pin(job.on_dead(ctx, failure)))
}

/// A registered type with its options, read once at the boot.
pub(crate) struct JobType {
    pub(crate) registration: &'static JobRegistration,
    pub(crate) options: JobOptions,
}

/// The job types of the binary that are on in the app, checked, and the queues this process
/// knows.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) types: HashMap<&'static str, JobType>,
    /// The queues the types name and those `jobs.queues` lists.
    pub(crate) queues: BTreeSet<String>,
    /// The types the binary links that are off in this app (their `when`): checked like the
    /// others, but not run nor enqueued.
    pub(crate) off: HashMap<&'static str, JobType>,
}

/// The prefix of the jobs of the Mailables.
pub(crate) const MAIL_PREFIX: &str = "mail:";

/// The prefix of the jobs of the notifications.
pub(crate) const NOTIFICATION_PREFIX: &str = "notification:";

use crate::events::LISTENER_PREFIX;

/// The crates whose jobs may use the `rwfw.` prefix.
const FRAMEWORK_CRATES: [&str; 4] = ["rwfw_core", "rwfw_tauri", "rwfw_cli", "rwfw_shared"];

/// A job's name: `[a-z0-9_.:-]`, 1 to 100 bytes.
pub(crate) fn valid_job_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        })
}

impl Registry {
    /// Every type `inventory` found, checked against the app's config: the boot's refusals.
    /// The types whose `when` is false are checked and left out.
    pub(crate) fn load(app: &AppConfig) -> anyhow::Result<Self> {
        Self::from_registrations_in(inventory::iter::<JobRegistration>, &app.jobs()?, |job| {
            job.when.is_none_or(|when| when(app))
        })
    }

    /// Every type on: the tests of the registry and of the schedule.
    #[cfg(test)]
    pub(crate) fn from_registrations(
        registrations: impl IntoIterator<Item = &'static JobRegistration>,
        config: &JobsConfig,
    ) -> anyhow::Result<Self> {
        Self::from_registrations_in(registrations, config, |_| true)
    }

    /// The registrations checked, those for which `on` is false left out of the types.
    pub(crate) fn from_registrations_in(
        registrations: impl IntoIterator<Item = &'static JobRegistration>,
        config: &JobsConfig,
        on: impl Fn(&JobRegistration) -> bool,
    ) -> anyhow::Result<Self> {
        let mut types: HashMap<&'static str, JobType> = HashMap::new();
        let mut off: HashMap<&'static str, JobType> = HashMap::new();
        let mut checked: HashMap<&'static str, &'static JobRegistration> = HashMap::new();
        let mut queues: BTreeSet<String> = config.queues.keys().cloned().collect();
        let mut sorted: Vec<&'static JobRegistration> = registrations.into_iter().collect();
        sorted.sort_by_key(|registration| (registration.name, registration.type_name));
        for registration in sorted {
            let name = registration.name;
            if !valid_job_name(name) {
                anyhow::bail!(
                    "job name `{name}` ({}) is not valid: use lower-case letters, digits, `_`, \
                     `.`, `:` and `-`, 1 to 100 bytes",
                    registration.type_name
                );
            }
            if let Some(other) = checked.get(name) {
                if let (true, true, Some(mail)) = (
                    other.mailable,
                    registration.mailable,
                    name.strip_prefix(MAIL_PREFIX),
                ) {
                    anyhow::bail!(
                        "two mailables are named `{mail}`: {} and {}",
                        qualified(other),
                        qualified(registration)
                    );
                }
                if let (true, true, Some(notification)) = (
                    other.notification,
                    registration.notification,
                    name.strip_prefix(NOTIFICATION_PREFIX),
                ) {
                    anyhow::bail!(
                        "notification {notification} is declared twice ({}, {}), or one names \
                         it in renamed_from",
                        qualified(other),
                        qualified(registration)
                    );
                }
                anyhow::bail!(
                    "job `{name}` is declared twice: {} and {}",
                    qualified(other),
                    qualified(registration)
                );
            }
            if name.starts_with(MAIL_PREFIX) != registration.mailable {
                if registration.mailable {
                    anyhow::bail!(
                        "the job of a mailable is named `mail:<name>`, not `{name}` ({})",
                        qualified(registration)
                    );
                }
                anyhow::bail!(
                    "job name `{name}` is reserved for mailables ({})",
                    qualified(registration)
                );
            }
            if name.starts_with(LISTENER_PREFIX) != registration.listener {
                if registration.listener {
                    anyhow::bail!(
                        "the job of a queued listener is named `listener:<name>`, not `{name}` \
                         ({})",
                        qualified(registration)
                    );
                }
                anyhow::bail!(
                    "job name `{name}` is reserved for queued listeners ({})",
                    qualified(registration)
                );
            }
            if name.starts_with(NOTIFICATION_PREFIX) != registration.notification {
                if registration.notification {
                    anyhow::bail!(
                        "the job of a notification is named `notification:<name>`, not `{name}` \
                         ({})",
                        qualified(registration)
                    );
                }
                anyhow::bail!(
                    "job name `{name}` is reserved for notifications ({})",
                    qualified(registration)
                );
            }
            let framework = FRAMEWORK_CRATES
                .iter()
                .any(|krate| registration.module_path.split("::").next() == Some(krate));
            let bare = name
                .strip_prefix(MAIL_PREFIX)
                .or_else(|| name.strip_prefix(LISTENER_PREFIX))
                .or_else(|| name.strip_prefix(NOTIFICATION_PREFIX))
                .unwrap_or(name);
            if bare.starts_with("rwfw.") && !framework {
                anyhow::bail!(
                    "job name `{name}` is reserved for rwfw ({})",
                    qualified(registration)
                );
            }
            let options = (registration.options)();
            options.check(name).map_err(anyhow::Error::msg)?;
            if let Some(after_dead) = options.after_dead {
                let kept = std::time::Duration::from_secs(config.retention.dead_days * 86_400);
                if after_dead > kept {
                    anyhow::bail!(
                        "job `{name}` holds its key {} after a dead job (after_dead), longer than \
                         the {}d dead jobs are kept (jobs.retention.dead_days)",
                        super::human(after_dead),
                        config.retention.dead_days
                    );
                }
            }
            if !on(registration) {
                // Checked as the others, so a change of config never changes what the boot
                // refuses; kept out of the types, the queues and the worker.
                checked.insert(name, registration);
                off.insert(
                    name,
                    JobType {
                        registration,
                        options,
                    },
                );
                continue;
            }
            checked.insert(name, registration);
            queues.insert(options.queue.to_string());
            types.insert(
                name,
                JobType {
                    registration,
                    options,
                },
            );
        }
        Ok(Self { types, queues, off })
    }

    /// Whether the binary links this type and its `when` is false in this app.
    pub(crate) fn is_off(&self, name: &str) -> bool {
        self.off.contains_key(name)
    }

    /// A type the binary links, on or off: the schedule's checks, which do not change with the
    /// config.
    pub(crate) fn linked(&self, name: &str) -> Option<&JobType> {
        self.types.get(name).or_else(|| self.off.get(name))
    }

    /// The names of the types that are off in this app, sorted.
    pub(crate) fn off_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self.off.keys().copied().collect();
        names.sort();
        names
    }

    /// Whether the binary has no job type: then no worker, maintenance or watcher runs.
    pub(crate) fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    pub(crate) fn get(&self, name: &str) -> Option<&JobType> {
        self.types.get(name)
    }

    /// The names this binary runs, with the framework's hook, sorted.
    pub(crate) fn runnable_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.types.keys().map(|name| name.to_string()).collect();
        names.push(DEAD_HOOK.to_string());
        names.sort();
        names
    }

    /// `billing.send_receipt and 3 more`, for the boot's refusal.
    pub(crate) fn summary(&self) -> String {
        let mut names: Vec<&str> = self.types.keys().copied().collect();
        names.sort();
        match names.len() {
            0 => String::new(),
            1 => names[0].to_string(),
            n => format!("{} and {} more", names[0], n - 1),
        }
    }

    /// The queues this process works, with their slots: the known queues, less those at 0.
    pub(crate) fn worked_queues(&self, config: &JobsConfig) -> BTreeMap<String, u32> {
        self.queues
            .iter()
            .map(|queue| (queue.clone(), config.concurrency_of(queue)))
            .filter(|(_, slots)| *slots > 0)
            .collect()
    }

    /// The queues `jobs.queues` lists that no type names: a warning at the boot.
    pub(crate) fn unused_listed_queues(&self, config: &JobsConfig) -> Vec<String> {
        let named: BTreeSet<&str> = self.types.values().map(|t| t.options.queue).collect();
        config
            .queues
            .keys()
            .filter(|queue| !named.contains(queue.as_str()))
            .cloned()
            .collect()
    }

    /// Whether a type with this name runs `on_dead`: unknown names do, as far as this binary
    /// can tell (a newer binary may know them).
    pub(crate) fn wants_hook(&self, name: &str) -> bool {
        if name == DEAD_HOOK {
            return false;
        }
        self.get(name)
            .map(|job| job.registration.has_on_dead)
            .unwrap_or(true)
    }
}

/// `my_app::billing::SendReceipt`, for messages.
fn qualified(registration: &JobRegistration) -> String {
    let ty = registration.type_name.trim();
    if ty.contains("::") {
        ty.to_string()
    } else {
        format!("{}::{ty}", registration.module_path)
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    macro_rules! job_named {
        ($ty:ident, $name:literal) => {
            #[derive(Serialize, Deserialize)]
            struct $ty;
            impl Job for $ty {
                const NAME: &'static str = $name;
                async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
                    Ok(())
                }
            }
        };
    }

    job_named!(MailByHand, "mail:billing.receipt");
    job_named!(Receipt, "mail:billing.receipt");
    job_named!(OldReceipt, "mail:billing.receipt");
    job_named!(NoPrefix, "billing.receipt");
    job_named!(Framework, "mail:rwfw.notice");
    job_named!(ListenerByHand, "listener:shop.email_customer");
    job_named!(EmailCustomer, "listener:shop.email_customer");
    job_named!(PlainListener, "shop.email_customer");

    static BY_HAND: JobRegistration =
        JobRegistration::new::<MailByHand>("MailByHand", "mod_billing::jobs");
    static RECEIPT: JobRegistration =
        JobRegistration::mailable::<Receipt>("Receipt", "mod_billing::mail");
    static OLD_RECEIPT: JobRegistration =
        JobRegistration::mailable::<OldReceipt>("OldReceipt", "mod_billing::mail");
    static NO_PREFIX: JobRegistration =
        JobRegistration::mailable::<NoPrefix>("NoPrefix", "mod_billing::mail");
    static APP_FRAMEWORK: JobRegistration =
        JobRegistration::mailable::<Framework>("Framework", "mod_billing::mail");
    static CORE_FRAMEWORK: JobRegistration =
        JobRegistration::mailable::<Framework>("Framework", "rwfw_core::mail");

    static LISTENER_BY_HAND: JobRegistration =
        JobRegistration::new::<ListenerByHand>("ListenerByHand", "mod_shop::jobs");
    static EMAIL_CUSTOMER: JobRegistration =
        JobRegistration::listener::<EmailCustomer>("email_customer", "mod_shop::listeners");
    static PLAIN_LISTENER: JobRegistration =
        JobRegistration::listener::<PlainListener>("plain", "mod_shop::listeners");

    fn load(registrations: Vec<&'static JobRegistration>) -> anyhow::Result<Registry> {
        Registry::from_registrations(registrations, &JobsConfig::default())
    }

    fn error(registrations: Vec<&'static JobRegistration>) -> String {
        match load(registrations) {
            Ok(_) => panic!("the registry loaded"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn the_mail_prefix_belongs_to_the_mailables() {
        assert_eq!(
            error(vec![&BY_HAND]),
            "job name `mail:billing.receipt` is reserved for mailables \
             (mod_billing::jobs::MailByHand)"
        );
        assert!(error(vec![&NO_PREFIX]).contains("is named `mail:<name>`"));
        assert!(load(vec![&RECEIPT]).is_ok());
    }

    #[test]
    fn the_listener_prefix_belongs_to_the_queued_listeners() {
        assert_eq!(
            error(vec![&LISTENER_BY_HAND]),
            "job name `listener:shop.email_customer` is reserved for queued listeners \
             (mod_shop::jobs::ListenerByHand)"
        );
        assert!(error(vec![&PLAIN_LISTENER]).contains("is named `listener:<name>`"));
        assert!(load(vec![&EMAIL_CUSTOMER]).is_ok());
    }

    #[test]
    fn two_mailables_with_one_name() {
        assert_eq!(
            error(vec![&RECEIPT, &OLD_RECEIPT]),
            "two mailables are named `billing.receipt`: mod_billing::mail::OldReceipt and \
             mod_billing::mail::Receipt"
        );
    }

    job_named!(NotificationByHand, "notification:shop.order_shipped");
    job_named!(Shipped, "notification:shop.order_shipped");
    job_named!(OldShipped, "notification:shop.order_shipped");
    job_named!(PlainNotification, "shop.order_shipped");

    static NOTIFICATION_BY_HAND: JobRegistration =
        JobRegistration::new::<NotificationByHand>("NotificationByHand", "mod_shop::jobs");
    static SHIPPED: JobRegistration =
        JobRegistration::notification::<Shipped>("Shipped", "mod_shop::notifications");
    static OLD_SHIPPED: JobRegistration = JobRegistration::notification_renamed::<OldShipped>(
        "notification:shop.order_shipped",
        "OldShipped",
        "mod_orders::notifications",
    );
    static PLAIN_NOTIFICATION: JobRegistration =
        JobRegistration::notification::<PlainNotification>("Plain", "mod_shop::notifications");

    #[test]
    fn the_notification_prefix_belongs_to_the_notifications() {
        assert_eq!(
            error(vec![&NOTIFICATION_BY_HAND]),
            "job name `notification:shop.order_shipped` is reserved for notifications \
             (mod_shop::jobs::NotificationByHand)"
        );
        assert!(error(vec![&PLAIN_NOTIFICATION]).contains("is named `notification:<name>`"));
        assert!(load(vec![&SHIPPED]).is_ok());
    }

    #[test]
    fn two_notifications_with_one_name() {
        assert_eq!(
            error(vec![&SHIPPED, &OLD_SHIPPED]),
            "notification shop.order_shipped is declared twice \
             (mod_orders::notifications::OldShipped, mod_shop::notifications::Shipped), or one \
             names it in renamed_from"
        );
    }

    job_named!(Sweep, "billing.sweep");
    job_named!(OtherSweep, "billing.sweep");
    static SWEEP: JobRegistration = JobRegistration::new::<Sweep>("Sweep", "mod_billing::jobs");
    static OTHER_SWEEP: JobRegistration =
        JobRegistration::new::<OtherSweep>("OtherSweep", "mod_billing::jobs");

    #[test]
    fn an_off_type_is_checked_and_left_out() {
        let off = |registration: &JobRegistration| registration.type_name != "Sweep";
        let registry =
            Registry::from_registrations_in(vec![&SWEEP, &RECEIPT], &JobsConfig::default(), off)
                .unwrap();
        assert!(registry.get("billing.sweep").is_none());
        assert!(registry.is_off("billing.sweep"));
        assert!(registry.linked("billing.sweep").is_some());
        assert_eq!(registry.off_names(), vec!["billing.sweep"]);
        assert!(registry.get("mail:billing.receipt").is_some());
        // The checks do not change with the config: a name declared twice is refused even
        // when one of the two is off.
        let refused = Registry::from_registrations_in(
            vec![&SWEEP, &OTHER_SWEEP],
            &JobsConfig::default(),
            off,
        )
        .map(|_| ())
        .unwrap_err();
        assert!(
            refused.to_string().contains("is declared twice"),
            "{refused}"
        );
    }

    #[test]
    fn the_rwfw_prefix_after_mail_belongs_to_the_framework() {
        assert!(error(vec![&APP_FRAMEWORK]).contains("is reserved for rwfw"));
        assert!(load(vec![&CORE_FRAMEWORK]).is_ok());
    }
}
