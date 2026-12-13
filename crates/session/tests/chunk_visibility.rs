use std::collections::VecDeque;

use anyhow::{Result, bail};
use native_session::chunk_visibility::{
    EntityVisibility, FullChunkStatus, FutureCompletion, FutureObservation, HolderStatus,
    HolderStatusCallbacks, StatusConfirmation,
};

fn name(status: FullChunkStatus) -> &'static str {
    match status {
        FullChunkStatus::Inaccessible => "INACCESSIBLE",
        FullChunkStatus::Full => "FULL",
        FullChunkStatus::BlockTicking => "BLOCK_TICKING",
        FullChunkStatus::EntityTicking => "ENTITY_TICKING",
    }
}

#[derive(Default)]
struct Callbacks {
    ready: bool,
    fail_enqueue: bool,
    fail_cancel: bool,
    trace_preparations: bool,
    trace_cancellations: bool,
    trace_demotions: bool,
    confirmations: Vec<(FullChunkStatus, StatusConfirmation)>,
    cancelled: Vec<FullChunkStatus>,
    demoted: Vec<FullChunkStatus>,
    queue: VecDeque<FullChunkStatus>,
    events: Vec<String>,
}

impl Callbacks {
    fn token(&self, status: FullChunkStatus, index: usize) -> StatusConfirmation {
        self.confirmations
            .iter()
            .filter(|(candidate, _)| *candidate == status)
            .nth(index)
            .unwrap()
            .1
            .clone()
    }

    fn complete(
        &mut self,
        holder: &mut HolderStatus,
        status: FullChunkStatus,
        index: usize,
        completion: FutureCompletion,
        record: bool,
    ) -> Result<bool> {
        let token = self.token(status, index);
        if record {
            self.events.push("complete".into());
        }
        holder.complete(&token, completion, self)
    }

    fn drain(&mut self) -> Result<()> {
        while let Some(status) = self.queue.pop_front() {
            self.events.push("run".into());
            self.notify_immediately(status)?;
        }
        Ok(())
    }
}

impl HolderStatusCallbacks for Callbacks {
    type Future = FullChunkStatus;

    fn prepare_future(&mut self, status: FullChunkStatus) -> Result<Self::Future> {
        if self.trace_preparations {
            self.events.push(format!("prepare:{}", name(status)));
        }
        Ok(status)
    }

    fn subscribe(
        &mut self,
        future: Self::Future,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation> {
        self.confirmations.push((future, confirmation));
        Ok(if self.ready {
            FutureObservation::Completed(FutureCompletion::Available)
        } else {
            FutureObservation::Pending
        })
    }

    fn cancel_confirmation(
        &mut self,
        status: FullChunkStatus,
        confirmation: &StatusConfirmation,
    ) -> Result<()> {
        assert!(self.confirmations.iter().any(|(candidate, token)| {
            *candidate == status && token.same_confirmation(confirmation)
        }));
        self.cancelled.push(status);
        if self.trace_cancellations {
            self.events.push(format!("cancel:{}", name(status)));
        }
        if self.fail_cancel {
            bail!("injected confirmation cancellation failure");
        }
        Ok(())
    }

    fn demote_future(&mut self, status: FullChunkStatus) -> Result<()> {
        self.demoted.push(status);
        if self.trace_demotions {
            self.events.push(format!("source:{}", name(status)));
        }
        Ok(())
    }

    fn enqueue_notification(&mut self, status: FullChunkStatus) -> Result<()> {
        self.events.push("queued".into());
        if self.fail_enqueue {
            bail!("injected executor failure");
        }
        self.queue.push_back(status);
        Ok(())
    }

    fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()> {
        self.events.push(format!("status:{}", name(status)));
        Ok(())
    }
}

fn cases() -> Result<Vec<(&'static str, String)>> {
    use FullChunkStatus::{BlockTicking, EntityTicking, Full};
    use FutureCompletion::{Available, Exceptional, Unavailable};

    let mut output = Vec::new();
    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(33, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, Full, 0, Available, true)?);
    callbacks.drain()?;
    output.push(("full", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    assert!(!callbacks.complete(&mut holder, Full, 0, Available, true)?);
    assert!(!callbacks.complete(&mut holder, BlockTicking, 0, Available, true)?);
    assert!(callbacks.complete(&mut holder, EntityTicking, 0, Available, true)?);
    callbacks.drain()?;
    output.push(("pending", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks {
        ready: true,
        ..Default::default()
    };
    holder.update(31, &mut callbacks)?;
    callbacks.drain()?;
    output.push(("ready", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, EntityTicking, 0, Available, true)?);
    holder.update(34, &mut callbacks)?;
    assert_eq!(holder.applied(), FullChunkStatus::Inaccessible);
    assert_eq!(callbacks.demoted, [Full, BlockTicking, EntityTicking]);
    callbacks.drain()?;
    output.push(("late", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    holder.update(32, &mut callbacks)?;
    assert!(!callbacks.complete(&mut holder, EntityTicking, 0, Available, true)?);
    callbacks.drain()?;
    output.push(("cancelled", callbacks.events.join(",")));

    for (label, completion) in [("unavailable", Unavailable), ("exceptional", Exceptional)] {
        let mut holder = HolderStatus::default();
        let mut callbacks = Callbacks::default();
        holder.update(31, &mut callbacks)?;
        assert!(callbacks.complete(&mut holder, EntityTicking, 0, completion, false)?);
        assert!(!callbacks.complete(&mut holder, EntityTicking, 0, Available, false)?);
        callbacks.drain()?;
        output.push((label, callbacks.events.join(",")));
    }

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(33, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, Full, 0, Available, true)?);
    holder.update(31, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, EntityTicking, 0, Available, true)?);
    callbacks.drain()?;
    output.push(("precompleted", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    holder.update(34, &mut callbacks)?;
    holder.update(32, &mut callbacks)?;
    assert!(!callbacks.complete(&mut holder, EntityTicking, 0, Available, true)?);
    assert!(callbacks.complete(&mut holder, BlockTicking, 1, Available, true)?);
    callbacks.drain()?;
    output.push(("reentry", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, EntityTicking, 0, Unavailable, false)?);
    holder.update(32, &mut callbacks)?;
    holder.update(31, &mut callbacks)?;
    assert!(callbacks.complete(&mut holder, EntityTicking, 1, Available, true)?);
    callbacks.drain()?;
    output.push(("retry", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks {
        trace_preparations: true,
        trace_cancellations: true,
        ..Default::default()
    };
    holder.update(33, &mut callbacks)?;
    holder.update(32, &mut callbacks)?;
    holder.update(31, &mut callbacks)?;
    callbacks.drain()?;
    output.push(("cancel-order", callbacks.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks::default();
    holder.update(31, &mut callbacks)?;
    callbacks.trace_cancellations = true;
    callbacks.trace_demotions = true;
    holder.update(34, &mut callbacks)?;
    callbacks.drain()?;
    output.push(("demote-order", callbacks.events.join(",")));
    Ok(output)
}

#[test]
fn queued_promotions_survive_demotion_and_failures_are_terminal() -> Result<()> {
    use FullChunkStatus::EntityTicking;
    assert_eq!(
        FullChunkStatus::Inaccessible.visibility(),
        EntityVisibility::Hidden
    );
    assert_eq!(
        FullChunkStatus::Full.visibility(),
        EntityVisibility::Tracked
    );
    assert_eq!(
        FullChunkStatus::BlockTicking.visibility(),
        EntityVisibility::Tracked
    );
    assert_eq!(EntityTicking.visibility(), EntityVisibility::Ticking);
    for (level, expected) in [
        (i32::MIN, EntityTicking),
        (31, EntityTicking),
        (32, FullChunkStatus::BlockTicking),
        (33, FullChunkStatus::Full),
        (34, FullChunkStatus::Inaccessible),
        (i32::MAX, FullChunkStatus::Inaccessible),
    ] {
        assert_eq!(FullChunkStatus::from_ticket_level(level), expected);
    }
    let result = cases()?;
    let late = result.iter().find(|(label, _)| *label == "late").unwrap();
    assert_eq!(
        late.1,
        "complete,queued,status:INACCESSIBLE,run,status:ENTITY_TICKING"
    );

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks {
        ready: true,
        fail_enqueue: true,
        ..Default::default()
    };
    assert!(holder.update(33, &mut callbacks).is_err());
    let events = callbacks.events.clone();
    assert!(holder.update(33, &mut callbacks).is_err());
    assert_eq!(callbacks.events, events);

    let mut holder = HolderStatus::default();
    let mut other = HolderStatus::default();
    let mut first = Callbacks::default();
    let mut second = Callbacks::default();
    holder.update(31, &mut first)?;
    other.update(31, &mut second)?;
    let foreign = first.token(EntityTicking, 0);
    assert!(
        other
            .complete(&foreign, FutureCompletion::Available, &mut second)
            .is_err()
    );
    assert!(second.queue.is_empty());

    for completion in [FutureCompletion::Unavailable, FutureCompletion::Exceptional] {
        let mut holder = HolderStatus::default();
        let mut callbacks = Callbacks::default();
        holder.update(33, &mut callbacks)?;
        assert!(callbacks.complete(&mut holder, FullChunkStatus::Full, 0, completion, false)?);
        holder.update(34, &mut callbacks)?;
        assert_eq!(callbacks.cancelled, [FullChunkStatus::Full]);
        assert!(callbacks.queue.is_empty());
    }

    let mut holder = HolderStatus::default();
    let mut callbacks = Callbacks {
        fail_cancel: true,
        ..Default::default()
    };
    holder.update(33, &mut callbacks)?;
    assert!(holder.update(34, &mut callbacks).is_err());
    assert!(holder.update(34, &mut callbacks).is_err());
    assert_eq!(callbacks.cancelled, [FullChunkStatus::Full]);
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn holder_status_notifications_match_java() -> Result<()> {
    use anyhow::{Context, ensure};
    use std::{path::PathBuf, process::Command};

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let _resources = native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("ChunkVisibilityOracle.java");
    std::fs::write(&source, include_str!("java/ChunkVisibilityOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("ChunkVisibilityOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let actual: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let row = line.strip_prefix("S ")?;
            let (label, events) = row.split_once(' ').unwrap_or((row, ""));
            Some((label, events))
        })
        .collect();
    let expected = cases()?;
    assert_eq!(actual.len(), expected.len());
    for ((actual_label, actual_events), (label, events)) in actual.iter().zip(expected) {
        assert_eq!((*actual_label, *actual_events), (label, events.as_str()));
    }
    Ok(())
}
