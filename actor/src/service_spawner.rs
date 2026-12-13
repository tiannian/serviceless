use std::future::Future;

use futures_util::{future::BoxFuture, FutureExt};

use crate::{
    runtime::{Spawner, TaskHandle},
    Commit, Context, RuntimedService,
};

/// Access to managed tasks. Only the service loop can consume task results.
///
/// ```compile_fail
/// use serviceless_actor::{Context, RuntimedService, runtime::Spawner};
/// fn take_result<S: RuntimedService>(ctx: &mut Context<S>) {
///     ctx.spawner().try_join_next();
/// }
/// ```
pub trait ServiceSpawner<S: RuntimedService>: Send {
    type TaskHandle: TaskHandle;

    /// Number of managed tasks awaiting collection, including commit producers.
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Run asynchronous work without a commit.
    fn spawn<F: Future<Output = ()> + Send + 'static>(&mut self, task: F) -> Self::TaskHandle;

    /// Run blocking work without a commit.
    fn spawn_blocking<F: FnOnce() + Send + 'static>(&mut self, task: F) -> Self::TaskHandle;

    /// Execute concurrently and apply the result on the service loop.
    /// Awaiting inside the commit delays subsequent handlers and commits.
    fn spawn_with_commit<F, T, C>(&mut self, task: F, commit: C) -> Self::TaskHandle
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
        C: for<'a, 'b> FnOnce(&'a mut S, &'b Context<S>, T) -> BoxFuture<'a, ()> + Send + 'static,
    {
        self.spawn_commit(async move {
            let result = task.await;
            let update: Commit<S> = Box::new(move |service, ctx| commit(service, ctx, result));
            update
        })
    }

    /// Spawn a task that constructs its own commit. Failed joins yield no update.
    fn spawn_commit<F>(&mut self, task: F) -> Self::TaskHandle
    where
        F: Future<Output = Commit<S>> + Send + 'static;
}

impl<S, P> ServiceSpawner<S> for P
where
    S: RuntimedService,
    P: Spawner<Option<Commit<S>>>,
{
    type TaskHandle = P::TaskHandle;

    fn len(&self) -> usize {
        Spawner::len(self)
    }

    fn spawn<F: Future<Output = ()> + Send + 'static>(&mut self, task: F) -> Self::TaskHandle {
        Spawner::spawn(self, task.map(|()| None))
    }

    fn spawn_blocking<F: FnOnce() + Send + 'static>(&mut self, task: F) -> Self::TaskHandle {
        Spawner::spawn_blocking(self, move || {
            task();
            None
        })
    }

    fn spawn_commit<F: Future<Output = Commit<S>> + Send + 'static>(
        &mut self,
        task: F,
    ) -> Self::TaskHandle {
        Spawner::spawn(self, task.map(Some))
    }
}
