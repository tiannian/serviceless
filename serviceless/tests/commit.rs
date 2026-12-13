use async_trait::async_trait;
use serviceless::{
    runtime::{OneshotReceiver, TaskHandle},
    Commit, Context, Envelope, Handler, Message, Metadata, Service, ServiceSpawner, TokioRuntime,
};
use std::{cell::Cell, time::Duration};
use tokio::{sync::oneshot, time::timeout};

struct Counter(Cell<usize>);

#[async_trait]
impl Service for Counter {
    type Runtime = TokioRuntime;
    type Stream = Box<dyn futures_util::Stream<Item = Envelope<Self>> + Send + Unpin>;
    fn metadata(&self) -> Metadata<'_> {
        Metadata { name: "counter" }
    }
}

fn context(service: &Counter) -> Context<Counter> {
    Context::with_stream(service, Box::new(futures_util::stream::pending()), None)
}

struct Read;
impl Message for Read {
    type Result = usize;
}
#[async_trait]
impl Handler<Read> for Counter {
    async fn handle(&mut self, _: Read, _: &mut Context<Self>) -> usize {
        self.0.get()
    }
}

struct Start(
    oneshot::Receiver<usize>,
    oneshot::Sender<()>,
    oneshot::Receiver<()>,
);
impl Message for Start {
    type Result = ();
}
#[async_trait]
impl Handler<Start> for Counter {
    async fn handle(&mut self, Start(work, entered, release): Start, ctx: &mut Context<Self>) {
        self.0.set(1);
        ctx.spawner().spawn_with_commit(
            async move { work.await.unwrap() },
            move |service, ctx, result| {
                let addr = ctx.addr();
                let publisher = ctx.publish_handle();
                Box::pin(async move {
                    entered.send(()).unwrap();
                    release.await.unwrap();
                    assert!(!addr.is_stop());
                    drop(publisher);
                    service.0.set(service.0.get() + result);
                })
            },
        );
    }
}

#[tokio::test]
async fn execute_allows_mail_and_async_commit_excludes_mail() {
    timeout(Duration::from_secs(5), async {
        let service = Counter(Cell::new(0));
        let (addr, run) = context(&service).run(service);
        let task = tokio::spawn(run);
        let (finish, work) = oneshot::channel();
        let (entered, inside) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        addr.call(Start(work, entered, wait)).await.unwrap();
        assert_eq!(addr.call(Read).await.unwrap(), 1);
        finish.send(41).unwrap();
        inside.await.unwrap();
        let read = addr.call(Read);
        tokio::pin!(read);
        assert!(futures_util::poll!(&mut read).is_pending());
        release.send(()).unwrap();
        assert_eq!(read.await.unwrap(), 42);
        addr.close_service();
        task.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ready_commits_share_turns_with_mail() {
    timeout(Duration::from_secs(5), async {
        let service = Counter(Cell::new(0));
        let mut ctx = context(&service);
        for _ in 0..12 {
            let handle = ctx.spawner().spawn_commit(async {
                let commit: Commit<Counter> = Box::new(|service, _| {
                    Box::pin(async move {
                        service.0.set(service.0.get() + 1);
                    })
                });
                commit
            });
            while !handle.is_finished() {
                tokio::task::yield_now().await;
            }
        }
        ctx.spawner().spawn(async {});
        ctx.spawner().spawn_blocking(|| {});
        assert_eq!(ctx.spawner().len(), 14);
        let (addr, run) = ctx.run(service);
        let read = addr.call(Read);
        tokio::pin!(read);
        assert!(futures_util::poll!(&mut read).is_pending());
        addr.close_service();
        run.await;
        assert_eq!(read.await.unwrap(), 1);
    })
    .await
    .unwrap();
}

#[async_trait]
impl Handler<Read> for Shutdown {
    async fn handle(&mut self, _: Read, _: &mut Context<Self>) -> usize {
        panic!("mail after stop")
    }
}

struct Shutdown(Option<oneshot::Sender<()>>);
#[async_trait]
impl Service for Shutdown {
    type Runtime = TokioRuntime;
    type Stream = serviceless::EmptyStream<Self>;
    fn metadata(&self) -> Metadata<'_> {
        Metadata { name: "shutdown" }
    }
    async fn stopped(&mut self, ctx: &mut Context<Self>) {
        self.0.take().unwrap().send(()).unwrap();
        ctx.spawner()
            .spawn_with_commit(async {}, |_, _, _| Box::pin(async {}));
    }
}

#[tokio::test]
async fn shutdown_releases_queued_calls_and_drains_mixed_tasks() {
    timeout(Duration::from_secs(5), async {
        let (release, wait) = oneshot::channel();
        let service = Shutdown(Some(release));
        let mut ctx = Context::new(&service);
        let (done, completed) = oneshot::channel();
        let (signal, notified) = oneshot::channel();
        ctx.spawner().spawn(async move {
            notified.await.unwrap();
            done.send(()).unwrap();
        });
        let addr = ctx.addr();
        addr.close_service();
        let queued = addr.call_raw(Read).unwrap();
        ctx.spawner().spawn_with_commit(
            async move {
                assert!(queued.recv().await.is_err());
                wait.await
            },
            move |service, ctx, result| {
                let addr = ctx.addr();
                Box::pin(async move {
                    result.unwrap();
                    assert!(service.0.is_none());
                    assert!(addr.is_stop());
                    signal.send(()).unwrap();
                })
            },
        );
        ctx.spawner()
            .spawn_with_commit(std::future::pending::<()>(), |_, _, _| panic!("aborted"))
            .abort();
        let (_, run) = ctx.run(service);
        run.await;
        completed.await.unwrap();
    })
    .await
    .unwrap();
}
