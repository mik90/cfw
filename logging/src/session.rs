use crate::diagnostics::LogStatus;
use crate::{
    BoxedLogError, Capture, DiagnosticKind, DiagnosticPolicy, LogDiagnostic, LogFileWriter,
    RECORDING_COMPLETE_ARTIFACT,
};
use callback::{loggable::LogSerializer, time::FrameworkTime};
#[cfg(feature = "serde")]
use callback_graph::execution_log::ExecutionLogMetadata;

/// Writer and status state for one logger shard. Captures are owned alongside
/// the session by its logging callback.
pub(crate) struct LogSession {
    writer: Box<dyn LogFileWriter>,
    #[cfg(feature = "serde")]
    execution_log: Option<ExecutionLogMetadata>,
    status: LogStatus,
    policy: DiagnosticPolicy,
    serializer: LogSerializer,
}
impl LogSession {
    pub(crate) fn with_registry(
        writer: impl LogFileWriter + 'static,
        registry: crate::intern_tables::Registry,
    ) -> Self {
        Self {
            writer: Box::new(writer),
            #[cfg(feature = "serde")]
            execution_log: None,
            status: LogStatus::new(registry),
            policy: DiagnosticPolicy::Silent,
            serializer: LogSerializer::default(),
        }
    }
    pub(crate) fn set_serializer(&mut self, serializer: LogSerializer) {
        self.serializer = serializer;
    }
    pub(crate) fn serializer(&self) -> LogSerializer {
        self.serializer
    }
    pub(crate) fn set_diagnostic_policy(&mut self, policy: DiagnosticPolicy) {
        self.policy = policy;
    }
    #[cfg(feature = "serde")]
    pub(crate) fn attach_execution_log_for(
        &mut self,
        metadata: ExecutionLogMetadata,
        mut channels: Vec<callback::ChannelName>,
    ) -> Result<(), BoxedLogError> {
        let mut descriptor = metadata.descriptor().clone();
        channels.retain(|channel| {
            channel.as_str() != callback::execution_log_schema::EXECUTION_LOG_CHANNEL
        });
        descriptor.logged_channels = channels;
        descriptor.logged_channels.sort();
        descriptor.logged_channels.dedup();
        self.status
            .registry
            .configure(metadata.intern_tables().clone())?;
        self.status.registry.recording(descriptor)?;
        self.execution_log = Some(metadata);
        Ok(())
    }
    pub(crate) fn status(&self) -> LogStatus {
        self.status.clone()
    }
    fn report(
        &self,
        kind: DiagnosticKind,
        at: Option<FrameworkTime>,
        channel: Option<&str>,
        error: impl ToString,
    ) {
        self.status.push(LogDiagnostic {
            kind,
            at,
            channel: channel.map(|name| self.status.registry.channel(name)),
            header: None,
            error: error.to_string(),
        });
    }
    fn flush_inner(
        &mut self,
        captures: &mut [Capture<'_>],
        at: Option<FrameworkTime>,
    ) -> Result<(), BoxedLogError> {
        self.status
            .registry
            .start(self.writer.as_mut(), &self.serializer)
            .inspect_err(|error| self.report(DiagnosticKind::Artifact, at, None, error))?;
        let mut first = None;
        for capture in captures {
            let channel = capture.channel().to_owned();
            if let Err(error) =
                capture.drain(|header, body| self.writer.store_message(&channel, &header, body))
            {
                use callback_graph::capture::{CaptureFailure, CaptureFailureKind};
                let (kind, header) = error
                    .downcast_ref::<CaptureFailure>()
                    .map(|e| {
                        (
                            match e.kind {
                                CaptureFailureKind::Overflow => DiagnosticKind::Overflow,
                                CaptureFailureKind::Serialization => DiagnosticKind::Serialization,
                                CaptureFailureKind::Write => DiagnosticKind::Write,
                                CaptureFailureKind::Receive => DiagnosticKind::Receive,
                            },
                            e.header,
                        )
                    })
                    .unwrap_or((DiagnosticKind::Capture, None));
                self.status.push(LogDiagnostic {
                    kind,
                    at,
                    channel: Some(self.status.registry.channel(&channel)),
                    header,
                    error: error.to_string(),
                });
                first.get_or_insert(error);
            }
        }
        #[cfg(feature = "serde")]
        if let Some(metadata) = &self.execution_log
            && metadata.dropped_records() != 0
        {
            let error: BoxedLogError = format!(
                "execution log overflow: {} records dropped",
                metadata.dropped_records()
            )
            .into();
            self.report(
                DiagnosticKind::Overflow,
                at,
                Some(callback::execution_log_schema::EXECUTION_LOG_CHANNEL),
                &error,
            );
            first.get_or_insert(error);
        }
        first.map_or(Ok(()), Err)
    }
    #[cfg(feature = "serde")]
    fn persist_incompleteness(&mut self, captures: &[Capture<'_>]) -> Result<(), BoxedLogError> {
        let errors = self.status.errors();
        if errors.is_empty() {
            return Ok(());
        }
        self.status
            .registry
            .start(self.writer.as_mut(), &self.serializer)?;
        let snapshot = crate::incompleteness::RecordingIncompleteness {
            captures: captures.iter().map(Capture::loss).collect(),
            execution_log_entries_dropped: self
                .execution_log
                .as_ref()
                .map_or(0, ExecutionLogMetadata::dropped_records),
            errors,
            diagnostics: self.status.diagnostics(),
        };
        self.writer.write_artifact(
            crate::incompleteness::RECORDING_INCOMPLETENESS_ARTIFACT,
            &self.serializer.to_vec(&snapshot)?,
        )
    }
    pub(crate) fn flush_at(
        &mut self,
        captures: &mut [Capture<'_>],
        at: FrameworkTime,
    ) -> Result<(), BoxedLogError> {
        self.flush_impl(captures, Some(at), true)
    }
    fn flush_impl(
        &mut self,
        captures: &mut [Capture<'_>],
        at: Option<FrameworkTime>,
        allow_panic: bool,
    ) -> Result<(), BoxedLogError> {
        let start = self.status.diagnostics().len();
        let result = self.flush_inner(captures, at);
        #[cfg(feature = "serde")]
        let result = {
            let marker = self.persist_incompleteness(captures);
            if let Err(error) = &marker {
                self.report(DiagnosticKind::Artifact, at, None, error);
            }
            result.and(marker)
        };
        let flushed = self.writer.flush();
        if let Err(error) = &flushed {
            self.report(DiagnosticKind::Flush, at, None, error);
            #[cfg(feature = "serde")]
            {
                if let Err(error) = self.persist_incompleteness(captures) {
                    self.report(DiagnosticKind::Artifact, at, None, error);
                }
                if let Err(error) = self.writer.flush() {
                    self.report(DiagnosticKind::Flush, at, None, error);
                }
            }
        }
        self.apply_policy(start, allow_panic);
        result.and(flushed)
    }
    fn apply_policy(&self, start: usize, allow_panic: bool) {
        let diagnostics = self.status.diagnostics();
        let new = &diagnostics[start..];
        match self.policy {
            DiagnosticPolicy::Print => {
                use std::io::Write;
                for diagnostic in new {
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "{}",
                        self.status.format(diagnostic)
                    );
                }
            }
            DiagnosticPolicy::Panic
                if allow_panic && !std::thread::panicking() && !new.is_empty() =>
            {
                panic!("logging failure: {}", self.status.format(&new[0]))
            }
            _ => {}
        }
    }
    pub(crate) fn finish(&mut self, captures: &mut [Capture<'_>]) -> Result<(), BoxedLogError> {
        self.finalize(captures, true)
    }
    /// Best-effort finalization for callback drop.
    pub(crate) fn finish_best_effort(
        &mut self,
        captures: &mut [Capture<'_>],
    ) -> Result<(), BoxedLogError> {
        self.finalize(captures, false)
    }
    fn finalize(
        &mut self,
        captures: &mut [Capture<'_>],
        allow_panic: bool,
    ) -> Result<(), BoxedLogError> {
        self.flush_impl(captures, None, allow_panic)?;
        if let Some(error) = self.status.errors().first() {
            return Err(format!("log session is incomplete: {error}").into());
        }
        Ok(())
    }
    pub(crate) fn write_clean_exit_artifact(&mut self) -> Result<(), BoxedLogError> {
        if let Err(error) = self
            .status
            .registry
            .start(self.writer.as_mut(), &self.serializer)
        {
            self.report(DiagnosticKind::Artifact, None, None, error.to_string());
            return Err(error);
        }
        #[cfg(feature = "serde")]
        let body = match self.serializer.to_vec(&()) {
            Ok(body) => body,
            Err(error) => {
                self.report(DiagnosticKind::Artifact, None, None, error.to_string());
                return Err(error);
            }
        };
        #[cfg(not(feature = "serde"))]
        let body = Vec::new();
        if let Err(error) = self
            .writer
            .write_artifact(RECORDING_COMPLETE_ARTIFACT, &body)
        {
            self.report(DiagnosticKind::Artifact, None, None, error.to_string());
            return Err(error);
        }
        if let Err(error) = self.writer.flush() {
            self.report(DiagnosticKind::Flush, None, None, error.to_string());
            return Err(error);
        }
        Ok(())
    }
}
