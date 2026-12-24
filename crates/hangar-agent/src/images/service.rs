//! containerd's interfaces for storage plugins, for one environment.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use prost_types::Timestamp;
use tokio::net::UnixListener;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_stream::Stream;
use tokio_stream::wrappers::{ReceiverStream, UnixListenerStream};
use tonic::transport::Server;
use tonic::{Request, Response, Status, Streaming};

use super::downloads::{FileInfo, Unfinished, Writer, pieces};
use super::layers::{Kind, Mount, Snapshot};
use super::{Error, Images};

/// The largest message that containerd sends.
const LARGEST_MESSAGE: usize = 16 << 20;

/// The code that is made from containerd's descriptions of the interfaces.
#[allow(clippy::all, clippy::pedantic, dead_code)]
mod api {
    pub mod types {
        tonic::include_proto!("containerd.types");
    }
    pub mod services {
        pub mod content {
            pub mod v1 {
                tonic::include_proto!("containerd.services.content.v1");
            }
        }
        pub mod snapshots {
            pub mod v1 {
                tonic::include_proto!("containerd.services.snapshots.v1");
            }
        }
    }
}

use api::services::content::v1 as content;
use api::services::content::v1::WriteAction;
use api::services::content::v1::content_server::{Content, ContentServer};
use api::services::snapshots::v1::snapshots_server::{Snapshots, SnapshotsServer};
use api::services::snapshots::v1::*;

#[derive(Clone)]
struct Service {
    images: Images,
    environment: String,
}

type Answer<T> = Result<Response<T>, Status>;

type Streamed<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

pub async fn serve(images: Images, environment: String, listener: UnixListener) {
    let service = Service { images, environment };
    let content = ContentServer::new(service.clone()).max_decoding_message_size(LARGEST_MESSAGE);
    let server = Server::builder().add_service(content).add_service(SnapshotsServer::new(service));
    if let Err(error) = server.serve_with_incoming(UnixListenerStream::new(listener)).await {
        eprintln!("hangar: {error}");
    }
}

impl From<Error> for Status {
    fn from(error: Error) -> Self {
        match error {
            Error::Exists(name) => Self::already_exists(format!("{name}: already exists")),
            Error::Missing(name) => Self::not_found(format!("{name}: not found")),
            Error::Busy(name) => Self::unavailable(format!("{name}: in use")),
            Error::Refused(why) => Self::failed_precondition(why),
            Error::Failed(error) => Self::internal(format!("{error:#}")),
        }
    }
}

impl Service {
    /// Runs it where it may wait for the disk.
    async fn with<T: Send + 'static>(&self, work: impl FnOnce(&Images, &str) -> Result<T, Error> + Send + 'static) -> Result<T, Status> {
        let (images, environment) = (self.images.clone(), self.environment.clone());
        let result = tokio::task::spawn_blocking(move || work(&images, &environment)).await;
        Ok(result.map_err(|error| Status::internal(error.to_string()))??)
    }
}

#[tonic::async_trait]
impl Snapshots for Service {
    async fn prepare(&self, request: Request<PrepareSnapshotRequest>) -> Answer<PrepareSnapshotResponse> {
        let PrepareSnapshotRequest { key, parent, labels, .. } = request.into_inner();
        let labels = labels.into_iter().collect();
        let mounts = self.with(move |images, environment| images.layers.prepare(environment, &key, &parent, Kind::Active, labels)).await?;
        Ok(Response::new(PrepareSnapshotResponse { mounts: mounts.into_iter().map(mount).collect() }))
    }

    async fn view(&self, request: Request<ViewSnapshotRequest>) -> Answer<ViewSnapshotResponse> {
        let ViewSnapshotRequest { key, parent, labels, .. } = request.into_inner();
        let labels = labels.into_iter().collect();
        let mounts = self.with(move |images, environment| images.layers.prepare(environment, &key, &parent, Kind::View, labels)).await?;
        Ok(Response::new(ViewSnapshotResponse { mounts: mounts.into_iter().map(mount).collect() }))
    }

    async fn mounts(&self, request: Request<MountsRequest>) -> Answer<MountsResponse> {
        let key = request.into_inner().key;
        let mounts = self.with(move |images, environment| images.layers.mounts(environment, &key)).await?;
        Ok(Response::new(MountsResponse { mounts: mounts.into_iter().map(mount).collect() }))
    }

    async fn commit(&self, request: Request<CommitSnapshotRequest>) -> Answer<()> {
        let CommitSnapshotRequest { name, key, labels, parent, .. } = request.into_inner();
        if !parent.is_empty() {
            // containerd asks only plugins that say they can.
            return Err(Status::unimplemented("a layer's parent can't change"));
        }
        let labels = labels.into_iter().collect();
        self.with(move |images, environment| images.layers.commit(environment, &name, &key, labels)).await?;
        Ok(Response::new(()))
    }

    async fn remove(&self, request: Request<RemoveSnapshotRequest>) -> Answer<()> {
        let key = request.into_inner().key;
        self.with(move |images, environment| images.layers.remove(environment, &key)).await?;
        Ok(Response::new(()))
    }

    async fn stat(&self, request: Request<StatSnapshotRequest>) -> Answer<StatSnapshotResponse> {
        let key = request.into_inner().key;
        let snapshot = self.with(move |images, environment| images.layers.find(environment, &key)).await?;
        Ok(Response::new(StatSnapshotResponse { info: Some(info(snapshot)) }))
    }

    async fn update(&self, request: Request<UpdateSnapshotRequest>) -> Answer<UpdateSnapshotResponse> {
        let UpdateSnapshotRequest { info: wanted, update_mask, .. } = request.into_inner();
        let wanted = wanted.ok_or_else(|| Status::invalid_argument("no snapshot"))?;
        let fields = update_mask.map(|mask| mask.paths).unwrap_or_default();
        let new: BTreeMap<_, _> = wanted.labels.into_iter().collect();
        let change = move |labels: &mut BTreeMap<String, String>| {
            if fields.is_empty() || fields.iter().any(|field| field == "labels") {
                *labels = new;
                return;
            }
            for name in fields.iter().filter_map(|field| field.strip_prefix("labels.")) {
                match new.get(name) {
                    Some(value) => labels.insert(name.to_owned(), value.clone()),
                    None => labels.remove(name),
                };
            }
        };
        let snapshot = self.with(move |images, environment| images.layers.change_labels(environment, &wanted.name, change)).await?;
        Ok(Response::new(UpdateSnapshotResponse { info: Some(info(snapshot)) }))
    }

    type ListStream = Streamed<ListSnapshotsResponse>;

    /// Lists all of them: containerd applies its filters to the answer itself.
    async fn list(&self, _: Request<ListSnapshotsRequest>) -> Answer<Self::ListStream> {
        let snapshots = self.with(|images, environment| images.layers.list(environment)).await?;
        let parts: Vec<_> =
            snapshots.chunks(100).map(|part| Ok(ListSnapshotsResponse { info: part.iter().cloned().map(info).collect() })).collect();
        Ok(Response::new(Box::pin(tokio_stream::iter(parts))))
    }

    async fn usage(&self, request: Request<UsageRequest>) -> Answer<UsageResponse> {
        let key = request.into_inner().key;
        let (size, inodes) = self.with(move |images, environment| images.layers.size(environment, &key)).await?;
        Ok(Response::new(UsageResponse { size: size as i64, inodes: inodes as i64 }))
    }

    /// Nothing is left to do: layers are deleted with their last snapshot.
    async fn cleanup(&self, _: Request<CleanupRequest>) -> Answer<()> {
        Ok(Response::new(()))
    }
}

#[tonic::async_trait]
impl Content for Service {
    async fn info(&self, request: Request<content::InfoRequest>) -> Answer<content::InfoResponse> {
        let digest = request.into_inner().digest;
        let file = self.with(move |images, environment| images.downloads.find(environment, &digest)).await?;
        Ok(Response::new(content::InfoResponse { info: Some(file_info(file)) }))
    }

    /// Labels are kept by containerd itself.
    async fn update(&self, _: Request<content::UpdateRequest>) -> Answer<content::UpdateResponse> {
        Err(Status::failed_precondition("files have no labels here"))
    }

    type ListStream = Streamed<content::ListContentResponse>;

    async fn list(&self, _: Request<content::ListContentRequest>) -> Answer<Self::ListStream> {
        let mut files = self.with(|images, environment| images.downloads.list(environment)).await?.into_iter().map(file_info).peekable();
        let mut parts = vec![];
        while files.peek().is_some() {
            parts.push(Ok(content::ListContentResponse { info: files.by_ref().take(100).collect() }));
        }
        Ok(Response::new(Box::pin(tokio_stream::iter(parts))))
    }

    async fn delete(&self, request: Request<content::DeleteContentRequest>) -> Answer<()> {
        let digest = request.into_inner().digest;
        self.with(move |images, environment| images.downloads.remove(environment, &digest)).await?;
        Ok(Response::new(()))
    }

    type ReadStream = Streamed<content::ReadContentResponse>;

    async fn read(&self, request: Request<content::ReadContentRequest>) -> Answer<Self::ReadStream> {
        let content::ReadContentRequest { digest, offset, size } = request.into_inner();
        let offset = u64::try_from(offset).map_err(|_| Status::out_of_range("an offset below 0"))?;
        let size = u64::try_from(size).ok().filter(|&size| size > 0);
        let file = self.with(move |images, environment| images.downloads.read(environment, &digest)).await?;
        let (sender, receiver) = mpsc::channel(2);
        tokio::task::spawn_blocking(move || {
            let pass = |offset: u64, data| sender.blocking_send(Ok(content::ReadContentResponse { offset: offset as i64, data })).is_ok();
            if let Err(error) = pieces(file, offset, size, pass) {
                let _ = sender.blocking_send(Err(Status::internal(error.to_string())));
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
    }

    async fn status(&self, request: Request<content::StatusRequest>) -> Answer<content::StatusResponse> {
        let name = request.into_inner().r#ref;
        let unfinished = self.with(move |images, environment| images.downloads.status(environment, &name)).await?;
        Ok(Response::new(content::StatusResponse { status: Some(status(unfinished)) }))
    }

    async fn list_statuses(&self, _: Request<content::ListStatusesRequest>) -> Answer<content::ListStatusesResponse> {
        let unfinished = self.with(|images, environment| images.downloads.statuses(environment)).await?;
        Ok(Response::new(content::ListStatusesResponse { statuses: unfinished.into_iter().map(status).collect() }))
    }

    type WriteStream = Streamed<content::WriteContentResponse>;

    async fn write(&self, request: Request<Streaming<content::WriteContentRequest>>) -> Answer<Self::WriteStream> {
        let (images, environment, mut requests) = (self.images.clone(), self.environment.clone(), request.into_inner());
        let (sender, receiver) = mpsc::channel(1);
        tokio::task::spawn_blocking(move || {
            let mut next = || Handle::current().block_on(requests.message());
            let mut write = || -> Result<(), Status> {
                let Some(mut request) = next()? else { return Ok(()) };
                if request.r#ref.is_empty() {
                    return Err(Status::invalid_argument("the first message has no name"));
                }
                let total = u64::try_from(request.total).unwrap_or(0);
                let mut writer = images.downloads.write(&environment, &request.r#ref, total, &request.expected)?;
                loop {
                    let is_last = request.action() == WriteAction::Commit;
                    let answer = write_part(&mut writer, request)?;
                    if sender.blocking_send(Ok(answer)).is_err() || is_last {
                        return Ok(());
                    }
                    let Some(following) = next()? else { return Ok(()) };
                    request = following;
                }
            };
            if let Err(error) = write() {
                let _ = sender.blocking_send(Err(error));
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
    }

    async fn abort(&self, request: Request<content::AbortRequest>) -> Answer<()> {
        let name = request.into_inner().r#ref;
        self.with(move |images, environment| images.downloads.abort(environment, &name)).await?;
        Ok(Response::new(()))
    }
}

fn write_part(writer: &mut Writer, request: content::WriteContentRequest) -> Result<content::WriteContentResponse, Status> {
    if !request.expected.is_empty() && writer.is_known(&request.expected) {
        writer.discard()?;
        return Err(Error::Exists(request.expected).into());
    }
    let action = request.action();
    if action != WriteAction::Stat {
        let offset = request.offset as u64;
        if offset == 0 && writer.status.size > 0 {
            writer.clear()?;
        } else if offset != writer.status.size {
            return Err(Status::out_of_range(format!("a write at {offset}, but {} bytes are there", writer.status.size)));
        }
        writer.write(&request.data)?;
        if action == WriteAction::Commit {
            writer.finish(request.total as u64, &request.expected)?;
        }
    }
    let Unfinished { started, updated, size, total, .. } = writer.status;
    Ok(content::WriteContentResponse {
        action: action.into(),
        started_at: Some(timestamp(started)),
        updated_at: Some(timestamp(updated)),
        offset: size as i64,
        total: total as i64,
        digest: writer.digest(),
    })
}

fn file_info(file: FileInfo) -> content::Info {
    let created = Some(timestamp(file.created));
    content::Info { digest: file.digest, size: file.size as i64, created_at: created, updated_at: created, labels: Default::default() }
}

fn status(unfinished: Unfinished) -> content::Status {
    content::Status {
        started_at: Some(timestamp(unfinished.started)),
        updated_at: Some(timestamp(unfinished.updated)),
        r#ref: unfinished.name,
        offset: unfinished.size as i64,
        total: unfinished.total as i64,
        expected: unfinished.expected,
    }
}

fn timestamp(time: Duration) -> Timestamp {
    Timestamp { seconds: time.as_secs() as i64, nanos: time.subsec_nanos() as i32 }
}

fn mount(mount: Mount) -> api::types::Mount {
    api::types::Mount { r#type: mount.kind.into(), source: mount.source, target: String::new(), options: mount.options }
}

fn info(snapshot: Snapshot) -> Info {
    let kind = match snapshot.kind {
        Kind::View => api::services::snapshots::v1::Kind::View,
        Kind::Active => api::services::snapshots::v1::Kind::Active,
        Kind::Committed => api::services::snapshots::v1::Kind::Committed,
    };
    Info {
        created_at: Some(timestamp(snapshot.created)),
        updated_at: Some(timestamp(snapshot.updated)),
        name: snapshot.name,
        parent: snapshot.parent,
        kind: kind as i32,
        labels: snapshot.labels.into_iter().collect(),
    }
}
