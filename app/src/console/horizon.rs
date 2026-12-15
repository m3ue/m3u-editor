//! `app:horizon`: Horizon's master (the crate's `horizon`), except that the optional queues'
//! supervisors (DVR, cached downloads, AIOStreams and SchedulesDirect) start only once their queue
//! has a job, as the editor's `OptionalQueueSupervisors` and
//! `app:start-optional-queue-supervisors` did. DVR's queue is checked every 5 seconds, since a
//! recording is queued as its show starts; the others every 30. Each idle supervisor keeps a worker process
//! running, about 40 MB, for a feature many installs never use. Once started, a supervisor stays
//! until the master stops. The container's supervisord runs this in place of `horizon`.

use std::time::{Duration, Instant};

use laravel::console::{Console, Signal, command};
use laravel_horizon::HorizonConfig;
use laravel_horizon::repositories::supervisors::MasterSupervisorRepository;
use laravel_horizon::supervisor::{self, MasterSupervisor};

/// The cache key `horizon:terminate --wait` sets, which the crate's master reads too.
const TERMINATE_WAIT: &str = "horizon:terminate:wait";

/// `SIGCONT`, which `horizon:continue` sends (the framework names only the common signals).
#[cfg(target_os = "macos")]
const SIGCONT: i32 = 19;
#[cfg(not(target_os = "macos"))]
const SIGCONT: i32 = 18;

/// A supervisor waiting for its queue's first job.
struct Waiting {
    name: &'static str,
    queue: String,
    /// How often its queue is checked.
    every: Duration,
    next_check: Instant,
}

/// The supervisors (`src/app.rs`'s `supervisors()`) that start once their queue has a job, with
/// their queue and how often it's checked.
fn optional_supervisors() -> [(&'static str, String, Duration); 4] {
    let every = |seconds| Duration::from_secs(seconds);
    [
        ("rust-dvr-queue", crate::config::dvr_queue_name(), every(5)),
        ("rust-cache-queue", crate::config::cache_queue_name(), every(30)),
        (
            "rust-aiostreams-queue",
            crate::config::aiostreams_queue_name(),
            every(30),
        ),
        ("rust-sd-queue", crate::config::schedules_direct_queue_name(), every(30)),
    ]
}

/// Start Horizon's master, with the optional queues' supervisors started when they get work
#[command("app:horizon", long_running)]
pub async fn horizon(console: &mut Console) -> laravel::Result<u8> {
    if MasterSupervisorRepository::current()?
        .find(&supervisor::name())
        .await?
        .is_some()
    {
        console.warn("A master supervisor is already running on this machine.");
        return Ok(0);
    }
    let config = laravel::config().get::<HorizonConfig>().cloned().unwrap_or_default();
    let environment = config
        .env
        .clone()
        .unwrap_or_else(|| laravel::config().app.env.as_str().to_owned());

    // The optional supervisors this install has (a feature switched off has none), started now
    // only when their queue already has jobs
    let mut waiting = Vec::new();
    for (name, queue, every) in optional_supervisors() {
        if planned(&config, name) && !has_jobs(&queue).await {
            waiting.push(Waiting {
                name,
                queue,
                every,
                next_check: Instant::now() + every,
            });
        }
    }
    let mut master = MasterSupervisor::new(environment, supervisor::process_spawner());
    master.deploy(&with_supervisors(&config, |name| {
        !waiting.iter().any(|waiting| waiting.name == name)
    }))?;
    console.info("Horizon started successfully.");
    if !waiting.is_empty() {
        let names: Vec<&str> = waiting.iter().map(|waiting| waiting.name).collect();
        console.info(format!("Waiting for jobs to start: {}", names.join(", ")));
    }

    run(&mut master, &config, waiting, console).await
}

/// The crate's master loop (`monitor()` and `ListensForSignals`), checking each waiting
/// supervisor's queue as often as it asks.
async fn run(
    master: &mut MasterSupervisor,
    config: &HorizonConfig,
    mut waiting: Vec<Waiting>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let (sender, mut signals) = tokio::sync::mpsc::unbounded_channel();
    console.trap(
        [
            Signal::Interrupt,
            Signal::Terminate,
            Signal::User1,
            Signal::User2,
            Signal::Unix(SIGCONT),
        ],
        move |signal| {
            let _ = sender.send(signal);
        },
    )?;
    master.persist().await?;
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut checker = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            Some(signal) = signals.recv() => match signal {
                Signal::Interrupt => {
                    console.info("Shutting down.");
                    return finish(master, config, 0).await;
                }
                Signal::Terminate => return finish(master, config, 0).await,
                Signal::User1 => master.restart(),
                Signal::User2 => master.pause(),
                _ => master.resume(),
            },
            _ = ticker.tick() => match master.loop_once(config).await {
                Ok(Some(status)) => return finish(master, config, status).await,
                Ok(None) => {}
                Err(error) => {
                    console.error(format!("Horizon's loop failed: {error}"));
                    tracing::error!(error = %error, "Horizon's loop failed");
                }
            },
            _ = checker.tick(), if !waiting.is_empty() => {
                let now = Instant::now();
                let mut index = 0;
                while index < waiting.len() {
                    let due = waiting[index].next_check <= now;
                    if due && has_jobs(&waiting[index].queue).await {
                        let name = waiting.remove(index).name;
                        master.deploy(&with_supervisors(config, |planned| planned == name))?;
                        master.persist().await?;
                        console.info(format!("Started {name}: its queue has jobs."));
                        continue;
                    }
                    if due {
                        waiting[index].next_check = now + waiting[index].every;
                    }
                    index += 1;
                }
            }
        }
    }
}

/// The crate's `terminate()`: waits for the workers unless `fast_termination` is on and
/// `horizon:terminate --wait` didn't ask to.
async fn finish(master: &mut MasterSupervisor, config: &HorizonConfig, status: u8) -> laravel::Result<u8> {
    let wait = if config.fast_termination {
        let wait = laravel::cache::get::<bool>(TERMINATE_WAIT)
            .await
            .ok()
            .flatten()
            .unwrap_or(false);
        let _ = laravel::cache::forget(TERMINATE_WAIT).await;
        wait
    } else {
        true
    };
    master.terminate(wait).await?;
    Ok(status)
}

/// Whether the config plans the supervisor `name` in any environment.
fn planned(config: &HorizonConfig, name: &str) -> bool {
    config
        .environments
        .values()
        .any(|supervisors| supervisors.contains_key(name))
}

/// The config with only the supervisors `keep` picks, for deploying them.
fn with_supervisors(config: &HorizonConfig, keep: impl Fn(&str) -> bool) -> HorizonConfig {
    let mut config = config.clone();
    for supervisors in config.environments.values_mut() {
        supervisors.retain(|name, _| keep(name));
    }
    config
}

/// Whether `queue` has a job a worker could take now (a delayed one once it's due). A queue that
/// can't be read counts as empty until the next check.
async fn has_jobs(queue: &str) -> bool {
    match laravel::queue::manager().sizes("redis", queue).await {
        Ok(sizes) => sizes.is_some_and(|sizes| sizes.pending > 0),
        Err(error) => {
            tracing::warn!(error = %error, queue, "Couldn't read the queue's size");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use laravel_horizon::{HorizonConfig, SupervisorConfig};

    use super::{planned, with_supervisors};

    #[test]
    fn deploys_only_the_supervisors_it_keeps() {
        let mut config = HorizonConfig::default();
        config.environments.clear();
        config.environment(
            "*",
            [
                ("rust-queue", SupervisorConfig::new()),
                ("rust-dvr-queue", SupervisorConfig::new()),
            ],
        );

        let core = with_supervisors(&config, |name| name != "rust-dvr-queue");
        assert_eq!(core.environments["*"].keys().collect::<Vec<_>>(), ["rust-queue"]);
        let dvr = with_supervisors(&config, |name| name == "rust-dvr-queue");
        assert_eq!(dvr.environments["*"].keys().collect::<Vec<_>>(), ["rust-dvr-queue"]);
        assert!(planned(&config, "rust-dvr-queue"));
        assert!(!planned(&config, "rust-sd-queue"));
    }
}
