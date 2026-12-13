use futures_util::{
    future::{BoxFuture, Either},
    stream::{empty, select, Empty, Select},
    FutureExt, StreamExt,
};
use prometheus_client::{
    metrics::{
        counter::Counter,
        gauge::Gauge,
        histogram::{exponential_buckets, Histogram},
    },
    registry::Registry,
};
use std::{future::Future, time::Instant};
use tracing::{debug, trace};

use crate::{
    runtime::{Runtime, Spawner, UnboundedReceiver, UnboundedSender},
    Envelope, Error, RoutedTopic, RuntimedService, ServiceAddress, Topic,
};

struct Metrics {
    pub pending_tasks: Gauge,

    pub message_processing_time: Histogram,
    pub pending_messages: Gauge,
    pub processed_messages: Counter,
}

impl Metrics {
    pub fn new() -> Self {
        let pending_tasks = Gauge::default();
        let message_processing_time = Histogram::new(exponential_buckets(
            0.001, // 1ms
            2.0, 16,
        ));
        let pending_messages = Gauge::default();
        let processed_messages = Counter::default();

        Self {
            pending_tasks,
            message_processing_time,
            pending_messages,
            processed_messages,
        }
    }

    pub fn register(&self, name: &str, registry: &mut Registry) {
        let sub_registry = registry
            .sub_registry_with_prefix("serviceless")
            .sub_registry_with_label(("service".into(), String::from(name).into()));

        sub_registry.register(
            "pending_tasks",
            "Number of pending tasks",
            self.pending_tasks.clone(),
        );

        sub_registry.register(
            "message_processing_time",
            "Time taken to process messages",
            self.message_processing_time.clone(),
        );

        sub_registry.register(
            "pending_messages",
            "Number of pending messages",
            self.pending_messages.clone(),
        );

        sub_registry.register(
            "processed_messages",
            "Number of processed messages",
            self.processed_messages.clone(),
        );
    }
}

/// A serialized, asynchronous update produced by a managed task.
pub type Commit<S> =
    Box<dyn for<'a> FnOnce(&'a mut S, &'a CommitContext<S>) -> BoxFuture<'a, ()> + Send + 'static>;

type Tasks<S> = <<S as RuntimedService>::Runtime as Runtime>::Spawner<Option<Commit<S>>>;
type Handle<S> = <Tasks<S> as Spawner<Option<Commit<S>>>>::TaskHandle;

/// Access to managed tasks. Only the service loop can consume task results.
///
/// ```compile_fail
/// use serviceless_actor::{Context, RuntimedService, runtime::Spawner};
/// fn take_result<S: RuntimedService>(ctx: &mut Context<S>) {
///     ctx.spawner().try_join_next();
/// }
/// ```
pub struct ContextSpawner<S: RuntimedService> {
    inner: Tasks<S>,
}

impl<S: RuntimedService> ContextSpawner<S> {
    /// Number of managed tasks awaiting collection, including commit producers.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn spawn<F: Future<Output = ()> + Send + 'static>(&mut self, task: F) -> Handle<S> {
        self.inner.spawn(task.map(|()| None))
    }

    pub fn spawn_blocking<F: FnOnce() + Send + 'static>(&mut self, task: F) -> Handle<S> {
        self.inner.spawn_blocking(move || {
            task();
            None
        })
    }
}

/// Read-only capabilities available during a commit. Only the sender needs to be
/// Sync, so the view can cross an await even with a non-Sync service stream.
///
/// ```compile_fail
/// use serviceless_actor::{CommitContext, RuntimedService};
/// fn nested<S: RuntimedService>(ctx: &CommitContext<S>) {
///     ctx.spawn_with_commit(async {}, |_, _, _| Box::pin(async {}));
/// }
/// ```
pub struct CommitContext<S: RuntimedService> {
    sender: <S::Runtime as Runtime>::UnboundedSender<Envelope<S>>,
}

impl<S: RuntimedService> CommitContext<S> {
    pub fn addr(&self) -> ServiceAddress<S> {
        ServiceAddress {
            sender: self.sender.clone(),
        }
    }

    pub fn publish_handle(&self) -> PublishHandle<S> {
        PublishHandle {
            sender: self.sender.clone(),
        }
    }
}

/// Context to run service
pub struct Context<S>
where
    S: RuntimedService,
{
    sender: <S::Runtime as Runtime>::UnboundedSender<Envelope<S>>,
    receiver: Select<<S::Runtime as Runtime>::UnboundedReceiver<Envelope<S>>, S::Stream>,
    tasks: ContextSpawner<S>,
    metrics: Metrics,

    stopped: bool,
}

impl<S> Context<S>
where
    S: RuntimedService<Stream = Empty<Envelope<S>>>,
{
    /// Create an empty context
    pub fn new(service: &S) -> Self {
        Self::with_stream(service, empty(), None)
    }

    pub fn new_with_registry(service: &S, registry: &mut Registry) -> Self {
        Self::with_stream(service, empty(), Some(registry))
    }

    pub fn new_with_registry_opt(service: &S, registry: Option<&mut Registry>) -> Self {
        Self::with_stream(service, empty(), registry)
    }
}

impl<S> Context<S>
where
    S: RuntimedService,
{
    /// Create a context with an additional stream of envelopes.
    pub fn with_stream(service: &S, stream: S::Stream, registry: Option<&mut Registry>) -> Self {
        let (sender, receiver) = <S::Runtime as Runtime>::unbounded();

        let ctx: Context<S> = Self {
            sender,
            receiver: select(receiver, stream),
            tasks: ContextSpawner {
                inner: S::Runtime::spawner(),
            },
            metrics: Metrics::new(),
            stopped: false,
        };

        let metadata = service.metadata();

        if let Some(registry) = registry {
            ctx.metrics.register(metadata.name, registry);
        }

        ctx
    }

    /// Get service's address
    ///
    /// Even if service not start, you can also get an address.
    /// But if you send message, the message maybe lost.
    pub fn addr(&self) -> ServiceAddress<S> {
        ServiceAddress {
            sender: self.sender.clone(),
        }
    }

    /// Get a publish handle
    pub fn publish_handle(&self) -> PublishHandle<S>
    where
        S: RuntimedService,
    {
        PublishHandle {
            sender: self.sender.clone(),
        }
    }

    /// Stop an service
    pub fn stop(&mut self) {
        let (receiver, _) = self.receiver.get_mut();
        receiver.close();

        self.stopped = true;
    }

    /// Mutable reference to the extra envelope stream from [`Self::with_stream`].
    ///
    /// Incoming mail from [`ServiceAddress`] is merged with this stream internally;
    /// it is not exposed here—only the user half `T` is.
    pub fn stream(&mut self) -> &mut S::Stream {
        let (_, stream) = self.receiver.get_mut();
        stream
    }

    /// Execute concurrently and apply the result on the service loop.
    /// Awaiting inside the commit delays subsequent handlers and commits.
    pub fn spawn_with_commit<F, T, C>(&mut self, task: F, commit: C) -> Handle<S>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
        C: for<'a> FnOnce(&'a mut S, &'a CommitContext<S>, T) -> BoxFuture<'a, ()> + Send + 'static,
    {
        self.spawn_commit(async move {
            let result = task.await;
            let update: Commit<S> = Box::new(move |service, ctx| commit(service, ctx, result));
            update
        })
    }

    /// Spawn a task that constructs its own commit. Failed joins yield no update.
    pub fn spawn_commit<F>(&mut self, task: F) -> Handle<S>
    where
        F: Future<Output = Commit<S>> + Send + 'static,
    {
        let handle = self.tasks.inner.spawn(task.map(Some));
        self.update_pending();
        handle
    }

    fn update_pending(&self) {
        self.metrics.pending_tasks.set(self.tasks.len() as i64);
    }

    /// Spawn ordinary work in the same task set as commit producers.
    pub fn spawner(&mut self) -> &mut ContextSpawner<S> {
        &mut self.tasks
    }

    pub(crate) fn receiver(
        &mut self,
    ) -> &mut <S::Runtime as Runtime>::UnboundedReceiver<Envelope<S>> {
        let (receiver, _) = self.receiver.get_mut();
        receiver
    }
}

impl<S> Context<S>
where
    S: RuntimedService,
{
    /// Start an service
    ///
    /// Returns the address and a future that should be spawned to run the service.
    /// The caller is responsible for spawning the returned future using their async runtime.
    pub fn run(self, service: S) -> (ServiceAddress<S>, impl Future<Output = ()> + Send) {
        let mut this = self;

        let address = this.addr();

        let mut service = service;

        let service_name = String::from(service.metadata().name);

        let future = async move {
            service.started(&mut this).await;

            let view = CommitContext {
                sender: this.sender.clone(),
            };
            this.update_pending();
            while !this.stopped {
                // Collect one completion before giving ready mail priority.
                if let Some(result) = this.tasks.inner.try_join_next() {
                    this.update_pending();
                    if let Ok(Some(commit)) = result {
                        commit(&mut service, &view).await;
                    }
                }

                trace!(target: "serviceless", "looping once begin");
                let event = if this.tasks.is_empty() {
                    Either::Left(this.receiver.next().await)
                } else {
                    let mail = this.receiver.next().fuse();
                    let task = this.tasks.inner.join_next().fuse();
                    futures_util::pin_mut!(mail, task);
                    futures_util::select_biased! {
                        envelope = mail => Either::Left(envelope),
                        result = task => Either::Right(result),
                    }
                };

                match event {
                    Either::Left(Some(e)) => {
                        let pending_messages = this.receiver().len();
                        this.metrics.pending_messages.set(pending_messages as i64);

                        let start_time = Instant::now();

                        debug!(target: "serviceless", "Received envelope from {}", service_name);

                        e.handle(&mut service, &mut this).await;

                        debug!(target: "serviceless", "Handled envelope from {}", service_name);

                        let duration = start_time.elapsed();
                        this.metrics
                            .message_processing_time
                            .observe(duration.as_secs_f64());

                        this.metrics.processed_messages.inc();
                    }
                    Either::Left(None) => break,
                    Either::Right(result) => {
                        this.update_pending();
                        if let Some(Ok(Some(commit))) = result {
                            commit(&mut service, &view).await;
                        }
                    }
                }
                this.update_pending();
                trace!(target: "serviceless", "looping once end");
            }

            // The hook may release resources needed by tasks or schedule final work.
            service.stopped(&mut this).await;
            this.update_pending();
            // Release unanswered calls before waiting for tasks that may await them.
            drop(this.receiver);
            this.metrics.pending_messages.set(0);
            while let Some(result) = this.tasks.inner.join_next().await {
                this.metrics.pending_tasks.set(this.tasks.len() as i64);
                if let Ok(Some(commit)) = result {
                    commit(&mut service, &view).await;
                }
            }
        };

        (address, future)
    }
}

pub struct PublishHandle<S>
where
    S: RuntimedService,
{
    pub(crate) sender: <S::Runtime as Runtime>::UnboundedSender<Envelope<S>>,
}

impl<S> PublishHandle<S>
where
    S: RuntimedService,
{
    /// Publish one item to a specific topic value.
    ///
    /// The actual delivery is still serialized through the service mailbox.
    pub fn publish<TopicT>(&self, topic: TopicT, item: TopicT::Item) -> Result<(), Error>
    where
        TopicT: Topic + RoutedTopic<S>,
        S: RuntimedService,
    {
        let env = Envelope::<S>::new_publish_topic::<TopicT>(topic, item);

        self.sender.send(env).map_err(|_| Error::ServiceStoped)?;

        Ok(())
    }
}
