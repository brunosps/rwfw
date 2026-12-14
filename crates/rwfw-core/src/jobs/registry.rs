//! The job types the binary links, registered through `inventory` by `#[job]` and
//! [`register!`](crate::jobs::register), and the boot's checks of their names.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::pin::Pin;

use super::{DEAD_HOOK, Failure, Job, JobContext, JobError, JobOptions};
use crate::config::JobsConfig;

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
        }
    }

    /// The job of a Mailable: `#[mailable]` registers `MailJob<T>` with it.
    pub const fn mailable<J: Job>(type_name: &'static str, module_path: &'static str) -> Self {
        let mut registration = Self::new::<J>(type_name, module_path);
        registration.mailable = true;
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

/// The job types of the binary, checked, and the queues this process knows.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) types: HashMap<&'static str, JobType>,
    /// The queues the types name and those `jobs.queues` lists.
    pub(crate) queues: BTreeSet<String>,
}

/// The prefix of the jobs of the Mailables.
pub(crate) const MAIL_PREFIX: &str = "mail:";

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
    /// Every type `inventory` found, checked against `config`: the boot's refusals.
    pub(crate) fn load(config: &JobsConfig) -> anyhow::Result<Self> {
        Self::from_registrations(inventory::iter::<JobRegistration>, config)
    }

    pub(crate) fn from_registrations(
        registrations: impl IntoIterator<Item = &'static JobRegistration>,
        config: &JobsConfig,
    ) -> anyhow::Result<Self> {
        let mut types: HashMap<&'static str, JobType> = HashMap::new();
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
            if let Some(other) = types.get(name) {
                if let (true, true, Some(mail)) = (
                    other.registration.mailable,
                    registration.mailable,
                    name.strip_prefix(MAIL_PREFIX),
                ) {
                    anyhow::bail!(
                        "two mailables are named `{mail}`: {} and {}",
                        qualified(other.registration),
                        qualified(registration)
                    );
                }
                anyhow::bail!(
                    "job `{name}` is declared twice: {} and {}",
                    qualified(other.registration),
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
            let framework = FRAMEWORK_CRATES
                .iter()
                .any(|krate| registration.module_path.split("::").next() == Some(krate));
            let bare = name.strip_prefix(MAIL_PREFIX).unwrap_or(name);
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
            queues.insert(options.queue.to_string());
            types.insert(
                name,
                JobType {
                    registration,
                    options,
                },
            );
        }
        Ok(Self { types, queues })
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
    fn two_mailables_with_one_name() {
        assert_eq!(
            error(vec![&RECEIPT, &OLD_RECEIPT]),
            "two mailables are named `billing.receipt`: mod_billing::mail::OldReceipt and \
             mod_billing::mail::Receipt"
        );
    }

    #[test]
    fn the_rwfw_prefix_after_mail_belongs_to_the_framework() {
        assert!(error(vec![&APP_FRAMEWORK]).contains("is reserved for rwfw"));
        assert!(load(vec![&CORE_FRAMEWORK]).is_ok());
    }
}
