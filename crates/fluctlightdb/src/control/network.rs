use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use openraft::errors::{
    Fatal, RPCError, RaftError, ReplicationClosed, StreamingError, Unreachable,
};
use openraft::network::RPCOption;
use openraft::raft::{
    AppendEntriesRequest, AppendError, AppendResult, SnapshotResponse, TransferLeaderRequest,
    TransferLeaderResponse, VoteRequest, VoteResponse,
};
use openraft::type_config::alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, VoteOf};
use openraft::{OptionalSend, RaftNetworkFactory, RaftNetworkV2};

use super::storage::ControlSnapshotData;
use super::types::{
    ControlCommand, ControlResponse, ControlState, ControlTypeConfig, NodeId, NodeMetadata,
};

const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const TLS_TIMEOUT: Duration = Duration::from_secs(5);
/// Raft wire protocol version. `/2` is the openraft 0.10 message set (full-snapshot transfer,
/// AppendResult); a `/1` (openraft 0.9) peer fails the TLS ALPN handshake instead of
/// misreading positional bincode frames. Upgrade a cluster with a cold restart.
const ALPN: &[u8] = b"fluctlight-raft/2";

#[derive(Clone)]
pub struct PeerIdentityBinder {
    nodes: BTreeMap<NodeId, NodeMetadata>,
}

impl PeerIdentityBinder {
    pub fn new(nodes: impl IntoIterator<Item = NodeMetadata>) -> Self {
        Self {
            nodes: nodes.into_iter().map(|node| (node.node_id, node)).collect(),
        }
    }

    pub fn verify(&self, claimed_node_id: NodeId, certificate_der: &[u8]) -> Result<(), String> {
        let registered = self
            .nodes
            .get(&claimed_node_id)
            .ok_or_else(|| "peer node id is not registered".to_string())?;
        if registered.certificate_sha256 != certificate_fingerprint(certificate_der) {
            return Err("peer certificate does not match registered node id".to_string());
        }
        Ok(())
    }
}

pub fn certificate_fingerprint(certificate_der: &[u8]) -> [u8; 32] {
    Sha256::digest(certificate_der).into()
}

#[derive(Clone, Default)]
pub struct PeerIdentityRegistry {
    nodes: Arc<RwLock<BTreeMap<NodeId, NodeMetadata>>>,
}

impl PeerIdentityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, node: NodeMetadata) {
        if let Ok(mut nodes) = self.nodes.write() {
            nodes.insert(node.node_id, node);
        }
    }

    pub fn replace(&self, nodes: impl IntoIterator<Item = NodeMetadata>) {
        if let Ok(mut registered) = self.nodes.write() {
            *registered = nodes.into_iter().map(|node| (node.node_id, node)).collect();
        }
    }

    pub fn verify(&self, node_id: NodeId, certificate_der: &[u8]) -> Result<(), String> {
        let nodes = self
            .nodes
            .read()
            .map_err(|_| "peer identity registry lock poisoned".to_string())?;
        let node = nodes
            .get(&node_id)
            .ok_or_else(|| "peer node id is not registered".to_string())?;
        if node.certificate_sha256 != certificate_fingerprint(certificate_der) {
            return Err("peer certificate does not match registered node id".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct TlsIdentity {
    pub node_id: NodeId,
    pub certificate_chain_der: Vec<Vec<u8>>,
    pub private_key_der: Vec<u8>,
    pub ca_certificate_der: Vec<u8>,
    pub server_name: String,
}

impl TlsIdentity {
    pub fn validate(&self) -> Result<(), String> {
        if self.node_id == 0 {
            return Err("TLS node id must be non-zero".to_string());
        }
        if self.certificate_chain_der.is_empty() {
            return Err("TLS certificate chain is required".to_string());
        }
        if self.private_key_der.is_empty() {
            return Err("TLS private key is required".to_string());
        }
        if self.ca_certificate_der.is_empty() {
            return Err("TLS CA certificate is required".to_string());
        }
        if self.server_name.is_empty() {
            return Err("TLS server name is required".to_string());
        }
        Ok(())
    }

    pub fn validate_crypto(&self) -> Result<(), String> {
        self.client_config()?;
        self.server_config()?;
        Ok(())
    }

    fn certificate_chain(&self) -> Vec<CertificateDer<'static>> {
        self.certificate_chain_der
            .iter()
            .cloned()
            .map(CertificateDer::from)
            .collect()
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.private_key_der.clone()))
    }

    fn roots(&self) -> Result<RootCertStore, String> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(self.ca_certificate_der.clone()))
            .map_err(|error| format!("invalid TLS CA certificate: {error}"))?;
        Ok(roots)
    }

    fn client_config(&self) -> Result<Arc<ClientConfig>, String> {
        self.validate()?;
        let mut config = ClientConfig::builder()
            .with_root_certificates(self.roots()?)
            .with_client_auth_cert(self.certificate_chain(), self.private_key())
            .map_err(|error| format!("invalid TLS client identity: {error}"))?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Arc::new(config))
    }

    fn server_config(&self) -> Result<Arc<ServerConfig>, String> {
        self.validate()?;
        let verifier = WebPkiClientVerifier::builder(Arc::new(self.roots()?))
            .build()
            .map_err(|error| format!("invalid TLS client CA: {error}"))?;
        let mut config = ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.certificate_chain(), self.private_key())
            .map_err(|error| format!("invalid TLS server identity: {error}"))?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Arc::new(config))
    }
}

pub trait RpcHandler: Send + Sync + 'static {
    fn handle(
        &self,
        payload: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send + '_>>;
}

#[derive(Debug, Serialize, Deserialize)]
struct RpcEnvelope {
    sender_node_id: NodeId,
    payload: Vec<u8>,
}

#[derive(Clone)]
pub struct MtlsRpcClient {
    identity: TlsIdentity,
    connector: TlsConnector,
}

impl MtlsRpcClient {
    pub fn new(identity: TlsIdentity) -> Result<Self, String> {
        let connector = TlsConnector::from(identity.client_config()?);
        Ok(Self {
            identity,
            connector,
        })
    }

    pub async fn request(
        &self,
        target: &NodeMetadata,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        if payload.len() > MAX_RPC_BYTES {
            return Err("RPC payload exceeds maximum size".to_string());
        }
        let tcp = tokio::time::timeout(TLS_TIMEOUT, TcpStream::connect(&target.raft_addr))
            .await
            .map_err(|_| "RPC TCP connect timed out".to_string())?
            .map_err(|error| format!("RPC TCP connect failed: {error}"))?;
        let server_name = ServerName::try_from(self.identity.server_name.clone())
            .map_err(|error| format!("invalid TLS server name: {error}"))?;
        let mut tls = tokio::time::timeout(TLS_TIMEOUT, self.connector.connect(server_name, tcp))
            .await
            .map_err(|_| "RPC TLS handshake timed out".to_string())?
            .map_err(|error| format!("RPC TLS handshake failed: {error}"))?;
        let peer_certificate = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certificates| certificates.first())
            .ok_or_else(|| "RPC server did not present a certificate".to_string())?;
        if certificate_fingerprint(peer_certificate.as_ref()) != target.certificate_sha256 {
            return Err("RPC server certificate does not match target node id".to_string());
        }
        let envelope = bincode::serialize(&RpcEnvelope {
            sender_node_id: self.identity.node_id,
            payload,
        })
        .map_err(|error| error.to_string())?;
        write_frame(&mut tls, &envelope).await?;
        let response = read_frame(&mut tls).await?;
        bincode::deserialize::<Result<Vec<u8>, String>>(&response)
            .map_err(|error| format!("invalid RPC response: {error}"))?
    }
}

pub struct MtlsRpcServer {
    local_addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl MtlsRpcServer {
    pub async fn start(
        bind_addr: &str,
        identity: TlsIdentity,
        peers: PeerIdentityRegistry,
        handler: Arc<dyn RpcHandler>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|error| format!("RPC bind failed: {error}"))?;
        let local_addr = listener.local_addr().map_err(|error| error.to_string())?;
        let acceptor = TlsAcceptor::from(identity.server_config()?);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            loop {
                let (tcp, _) = tokio::select! {
                    _ = &mut shutdown_rx => return Ok(()),
                    accepted = listener.accept() => {
                        accepted.map_err(|error| format!("RPC accept failed: {error}"))?
                    }
                };
                let acceptor = acceptor.clone();
                let peers = peers.clone();
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let _ = handle_connection(tcp, acceptor, peers, handler).await;
                });
            }
        });
        Ok(Self {
            local_addr,
            shutdown: Some(shutdown_tx),
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn shutdown(mut self) -> Result<(), String> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.task
            .await
            .map_err(|error| format!("RPC server task failed: {error}"))?
    }
}

async fn handle_connection(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    peers: PeerIdentityRegistry,
    handler: Arc<dyn RpcHandler>,
) -> Result<(), String> {
    let mut tls = tokio::time::timeout(TLS_TIMEOUT, acceptor.accept(tcp))
        .await
        .map_err(|_| "RPC TLS handshake timed out".to_string())?
        .map_err(|error| format!("RPC TLS handshake failed: {error}"))?;
    let peer_certificate = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .ok_or_else(|| "RPC client did not present a certificate".to_string())?
        .as_ref()
        .to_vec();
    let frame = read_frame(&mut tls).await?;
    let envelope: RpcEnvelope =
        bincode::deserialize(&frame).map_err(|error| format!("invalid RPC request: {error}"))?;
    peers.verify(envelope.sender_node_id, &peer_certificate)?;
    let response = handler.handle(envelope.payload).await;
    let encoded = bincode::serialize(&response).map_err(|error| error.to_string())?;
    write_frame(&mut tls, &encoded).await
}

async fn write_frame<S>(stream: &mut S, payload: &[u8]) -> Result<(), String>
where
    S: AsyncWriteExt + Unpin,
{
    if payload.len() > MAX_RPC_BYTES {
        return Err("RPC frame exceeds maximum size".to_string());
    }
    stream
        .write_u32(payload.len() as u32)
        .await
        .map_err(|error| error.to_string())?;
    stream
        .write_all(payload)
        .await
        .map_err(|error| error.to_string())?;
    stream.flush().await.map_err(|error| error.to_string())
}

async fn read_frame<S>(stream: &mut S) -> Result<Vec<u8>, String>
where
    S: AsyncReadExt + Unpin,
{
    let length = stream.read_u32().await.map_err(|error| error.to_string())? as usize;
    if length > MAX_RPC_BYTES {
        return Err("RPC frame exceeds maximum size".to_string());
    }
    let mut payload = vec![0; length];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|error| error.to_string())?;
    Ok(payload)
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RaftRpcRequest {
    AppendEntries(AppendEntriesRequest<ControlTypeConfig>),
    Vote(VoteRequest<ControlTypeConfig>),
    PreVote(VoteRequest<ControlTypeConfig>),
    /// One chunk of a snapshot transfer. A snapshot can exceed one RPC frame (`ControlState`
    /// keeps every applied request id), so it is sent in `SNAPSHOT_CHUNK_BYTES` pieces under a
    /// fresh `transfer_id`; the last chunk carries the vote and metadata and triggers install.
    InstallSnapshotChunk {
        transfer_id: String,
        offset: u64,
        data: Vec<u8>,
        finish: Option<SnapshotFinish>,
    },
    TransferLeader(TransferLeaderRequest<ControlTypeConfig>),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SnapshotFinish {
    pub(crate) vote: VoteOf<ControlTypeConfig>,
    pub(crate) meta: SnapshotMetaOf<ControlTypeConfig>,
}

/// Snapshot bytes per chunk: well under `MAX_RPC_BYTES` after bincode/envelope overhead.
const SNAPSHOT_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on one assembled snapshot, so a peer cannot make a node buffer without limit.
const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024 * 1024;
/// Partially received transfers kept at once; the oldest is dropped beyond this. Only the
/// leader sends snapshots, so two covers a leader change while an old transfer is still staged.
const MAX_STAGED_SNAPSHOTS: usize = 2;
/// A staged transfer that has received no chunk for this long is abandoned (the sender failed or
/// restarted under a new id) and its buffer is released.
pub(crate) const SNAPSHOT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

struct StagedSnapshot {
    transfer_id: String,
    last_chunk: Instant,
    buffer: Vec<u8>,
}

/// Receiver-side staging for chunked snapshot transfers. Each transfer has its own buffer keyed
/// by a sender-generated id, so a retried or overlapping transfer never appends to another one.
#[derive(Default)]
pub(crate) struct SnapshotAssembler {
    staged: std::sync::Mutex<Vec<StagedSnapshot>>,
}

impl SnapshotAssembler {
    /// Append `data` at `offset` to transfer `transfer_id`; returns the whole snapshot when
    /// `finish` is set. A chunk at the wrong offset drops the transfer, and the sender restarts.
    pub(crate) fn receive(
        &self,
        transfer_id: &str,
        offset: u64,
        data: Vec<u8>,
        finish: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        self.receive_at(Instant::now(), transfer_id, offset, data, finish)
    }

    fn receive_at(
        &self,
        now: Instant,
        transfer_id: &str,
        offset: u64,
        data: Vec<u8>,
        finish: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let mut staged = self
            .staged
            .lock()
            .map_err(|_| "snapshot staging lock poisoned".to_string())?;
        Self::drop_idle(&mut staged, now);
        let position = staged.iter().position(|s| s.transfer_id == transfer_id);
        let mut buffer = match (position, offset) {
            (Some(index), _) => staged.remove(index).buffer,
            (None, 0) => Vec::new(),
            (None, _) => return Err("snapshot transfer is unknown or was dropped".to_string()),
        };
        if buffer.len() as u64 != offset {
            return Err(format!(
                "snapshot chunk offset {offset} does not follow {} received bytes",
                buffer.len()
            ));
        }
        if buffer.len() + data.len() > MAX_SNAPSHOT_BYTES {
            return Err("snapshot exceeds the maximum assembled size".to_string());
        }
        buffer.extend_from_slice(&data);
        if finish {
            return Ok(Some(buffer));
        }
        if staged.len() >= MAX_STAGED_SNAPSHOTS {
            staged.remove(0);
        }
        staged.push(StagedSnapshot {
            transfer_id: transfer_id.to_string(),
            last_chunk: now,
            buffer,
        });
        Ok(None)
    }

    /// Release transfers that have been idle for `SNAPSHOT_IDLE_TIMEOUT`. Called on every chunk
    /// and periodically by the node, so abandoned buffers are freed even when no transfer follows.
    pub(crate) fn expire_idle(&self) {
        self.expire_idle_at(Instant::now());
    }

    fn expire_idle_at(&self, now: Instant) {
        if let Ok(mut staged) = self.staged.lock() {
            Self::drop_idle(&mut staged, now);
        }
    }

    fn drop_idle(staged: &mut Vec<StagedSnapshot>, now: Instant) {
        staged.retain(|s| now.saturating_duration_since(s.last_chunk) < SNAPSHOT_IDLE_TIMEOUT);
    }

    #[cfg(test)]
    fn staged_bytes(&self) -> usize {
        self.staged
            .lock()
            .map(|staged| staged.iter().map(|s| s.buffer.len()).sum())
            .unwrap_or(0)
    }
}

/// Serializable form of openraft's `AppendResult` (`AppendError` has no serde derive).
/// The optional conflict hint is an optimisation and is not carried.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum WireAppendResult {
    Accepted(Option<LogIdOf<ControlTypeConfig>>),
    Conflict(LogIdOf<ControlTypeConfig>),
    HigherVote(VoteOf<ControlTypeConfig>),
}

impl From<AppendResult<ControlTypeConfig>> for WireAppendResult {
    fn from(result: AppendResult<ControlTypeConfig>) -> Self {
        match result {
            Ok(last) => Self::Accepted(last),
            Err(AppendError::Conflict { log_id, hint: _ }) => Self::Conflict(log_id),
            Err(AppendError::HigherVote(vote)) => Self::HigherVote(vote),
        }
    }
}

impl From<WireAppendResult> for AppendResult<ControlTypeConfig> {
    fn from(result: WireAppendResult) -> Self {
        match result {
            WireAppendResult::Accepted(last) => Ok(last),
            WireAppendResult::Conflict(log_id) => Err(AppendError::Conflict { log_id, hint: None }),
            WireAppendResult::HigherVote(vote) => Err(AppendError::HigherVote(vote)),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RaftRpcResponse {
    AppendEntries(Result<WireAppendResult, RaftError<ControlTypeConfig>>),
    Vote(Result<VoteResponse<ControlTypeConfig>, RaftError<ControlTypeConfig>>),
    SnapshotChunkAccepted,
    SnapshotChunkRejected(String),
    InstallFullSnapshot(Result<SnapshotResponse<ControlTypeConfig>, Fatal<ControlTypeConfig>>),
    TransferLeader(Result<TransferLeaderResponse<ControlTypeConfig>, Fatal<ControlTypeConfig>>),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ControlRpcRequest {
    Raft(RaftRpcRequest),
    Propose(ControlCommand),
    LinearizableRead,
    AddLearner(NodeMetadata),
    ChangeMembership {
        voters: std::collections::BTreeSet<NodeId>,
        expected_membership_epoch: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ControlRpcResponse {
    Raft(RaftRpcResponse),
    Propose(Result<ControlResponse, String>),
    LinearizableRead(Result<ControlState, String>),
    Operation(Result<(), String>),
}

#[derive(Clone)]
pub struct MtlsRaftNetworkFactory {
    client: MtlsRpcClient,
}

impl MtlsRaftNetworkFactory {
    pub fn new(identity: TlsIdentity) -> Result<Self, String> {
        Ok(Self {
            client: MtlsRpcClient::new(identity)?,
        })
    }
}

pub struct MtlsRaftNetwork {
    client: MtlsRpcClient,
    node: NodeMetadata,
}

impl RaftNetworkFactory<ControlTypeConfig> for MtlsRaftNetworkFactory {
    type Network = MtlsRaftNetwork;

    async fn new_client(&mut self, _target: NodeId, node: &NodeMetadata) -> Self::Network {
        MtlsRaftNetwork {
            client: self.client.clone(),
            node: node.clone(),
        }
    }
}

impl RaftNetworkV2<ControlTypeConfig> for MtlsRaftNetwork {
    type SnapshotData = ControlSnapshotData;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<ControlTypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<ControlTypeConfig>, RPCError<ControlTypeConfig>> {
        match self.send(RaftRpcRequest::AppendEntries(rpc)).await? {
            RaftRpcResponse::AppendEntries(Ok(result)) => Ok(result.into()),
            RaftRpcResponse::AppendEntries(Err(error)) => Err(remote_error(error)),
            _ => Err(network_error("unexpected append-entries RPC response")),
        }
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<ControlTypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<ControlTypeConfig>, RPCError<ControlTypeConfig>> {
        match self.send(RaftRpcRequest::Vote(rpc)).await? {
            RaftRpcResponse::Vote(Ok(response)) => Ok(response),
            RaftRpcResponse::Vote(Err(error)) => Err(remote_error(error)),
            _ => Err(network_error("unexpected vote RPC response")),
        }
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<ControlTypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<ControlTypeConfig>, RPCError<ControlTypeConfig>> {
        match self.send(RaftRpcRequest::PreVote(rpc)).await? {
            RaftRpcResponse::Vote(Ok(response)) => Ok(response),
            RaftRpcResponse::Vote(Err(error)) => Err(remote_error(error)),
            _ => Err(network_error("unexpected pre-vote RPC response")),
        }
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<ControlTypeConfig>,
        snapshot: SnapshotOf<ControlTypeConfig, ControlSnapshotData>,
        cancel: impl std::future::Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<ControlTypeConfig>, StreamingError<ControlTypeConfig>> {
        let transfer = send_snapshot_chunks(self, vote, snapshot);
        tokio::select! {
            closed = cancel => Err(StreamingError::Closed(closed)),
            result = transfer => result,
        }
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<ControlTypeConfig>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<ControlTypeConfig>, RPCError<ControlTypeConfig>> {
        match self.send(RaftRpcRequest::TransferLeader(req)).await? {
            RaftRpcResponse::TransferLeader(Ok(response)) => Ok(response),
            RaftRpcResponse::TransferLeader(Err(error)) => Err(remote_error(error)),
            _ => Err(network_error("unexpected transfer-leader RPC response")),
        }
    }
}

async fn send_snapshot_chunks(
    network: &MtlsRaftNetwork,
    vote: VoteOf<ControlTypeConfig>,
    snapshot: SnapshotOf<ControlTypeConfig, ControlSnapshotData>,
) -> Result<SnapshotResponse<ControlTypeConfig>, StreamingError<ControlTypeConfig>> {
    let data = snapshot.snapshot.into_inner();
    let transfer_id = uuid::Uuid::new_v4().simple().to_string();
    let mut finish = Some(SnapshotFinish {
        vote,
        meta: snapshot.meta,
    });
    let mut offset = 0usize;
    loop {
        let end = (offset + SNAPSHOT_CHUNK_BYTES).min(data.len());
        let last = end == data.len();
        let request = RaftRpcRequest::InstallSnapshotChunk {
            transfer_id: transfer_id.clone(),
            offset: offset as u64,
            data: data[offset..end].to_vec(),
            finish: if last { finish.take() } else { None },
        };
        match network.send(request).await.map_err(streaming_unreachable)? {
            RaftRpcResponse::SnapshotChunkAccepted if !last => {}
            RaftRpcResponse::InstallFullSnapshot(Ok(response)) if last => return Ok(response),
            RaftRpcResponse::InstallFullSnapshot(Err(error)) => {
                return Err(StreamingError::Unreachable(Unreachable::from_string(
                    format!("remote snapshot install failed: {error}"),
                )))
            }
            RaftRpcResponse::SnapshotChunkRejected(reason) => {
                return Err(StreamingError::Unreachable(Unreachable::from_string(
                    format!("remote rejected snapshot chunk: {reason}"),
                )))
            }
            _ => {
                return Err(StreamingError::Unreachable(Unreachable::from_string(
                    "unexpected install-snapshot RPC response",
                )))
            }
        }
        offset = end;
    }
}

impl MtlsRaftNetwork {
    async fn send(
        &self,
        request: RaftRpcRequest,
    ) -> Result<RaftRpcResponse, RPCError<ControlTypeConfig>> {
        let payload = bincode::serialize(&ControlRpcRequest::Raft(request))
            .map_err(|error| network_error(&format!("could not encode Raft RPC: {error}")))?;
        let response = self
            .client
            .request(&self.node, payload)
            .await
            .map_err(|error| network_error(&error))?;
        match bincode::deserialize(&response)
            .map_err(|error| network_error(&format!("could not decode Raft RPC: {error}")))?
        {
            ControlRpcResponse::Raft(response) => Ok(response),
            _ => Err(network_error("unexpected control RPC response")),
        }
    }
}

fn network_error(message: &str) -> RPCError<ControlTypeConfig> {
    Unreachable::from_string(message).into()
}

/// openraft 0.10 expects a failure on the remote node (for example a `Fatal` there) to be
/// reported as `Unreachable` rather than as a typed remote error.
fn remote_error(error: impl std::fmt::Display) -> RPCError<ControlTypeConfig> {
    Unreachable::from_string(format!("remote Raft error: {error}")).into()
}

fn streaming_unreachable(error: RPCError<ControlTypeConfig>) -> StreamingError<ControlTypeConfig> {
    match error {
        RPCError::Unreachable(error) => StreamingError::Unreachable(error),
        RPCError::Timeout(error) => StreamingError::Timeout(error),
        RPCError::Network(error) => StreamingError::Network(error),
        RPCError::RemoteError(error) => {
            StreamingError::Unreachable(Unreachable::from_string(error.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::types::NodeMetadata;
    use rcgen::{
        BasicConstraints, Certificate, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    #[test]
    fn peer_certificate_must_match_registered_node_id() {
        let certificate = b"node-one-certificate";
        let node = NodeMetadata {
            node_id: 1,
            raft_addr: "127.0.0.1:9101".into(),
            api_addr: "127.0.0.1:9201".into(),
            certificate_sha256: certificate_fingerprint(certificate),
        };
        let binder = PeerIdentityBinder::new([node]);

        assert!(binder.verify(1, certificate).is_ok());
        assert!(binder.verify(2, certificate).is_err());
        assert!(binder.verify(1, b"attacker-certificate").is_err());
    }

    struct Echo;

    impl RpcHandler for Echo {
        fn handle(
            &self,
            payload: Vec<u8>,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send + '_>> {
            Box::pin(async move { Ok(payload) })
        }
    }

    fn test_ca() -> (Certificate, KeyPair) {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
        ];
        let key = KeyPair::generate().unwrap();
        (params.self_signed(&key).unwrap(), key)
    }

    fn test_identity(node_id: NodeId, ca: &Certificate, ca_key: &KeyPair) -> TlsIdentity {
        let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, ca, ca_key).unwrap();
        TlsIdentity {
            node_id,
            certificate_chain_der: vec![cert.der().to_vec()],
            private_key_der: key.serialize_der(),
            ca_certificate_der: ca.der().to_vec(),
            server_name: "localhost".into(),
        }
    }

    #[tokio::test]
    async fn mtls_round_trip_requires_registered_certificate_and_node_identity() {
        let (ca, ca_key) = test_ca();
        let server_identity = test_identity(1, &ca, &ca_key);
        let client_identity = test_identity(2, &ca, &ca_key);
        let registry = PeerIdentityRegistry::new();
        registry.register(NodeMetadata {
            node_id: 2,
            certificate_sha256: certificate_fingerprint(&client_identity.certificate_chain_der[0]),
            ..NodeMetadata::default()
        });
        let server = MtlsRpcServer::start(
            "127.0.0.1:0",
            server_identity.clone(),
            registry,
            Arc::new(Echo),
        )
        .await
        .unwrap();
        let target = NodeMetadata {
            node_id: 1,
            raft_addr: server.local_addr().to_string(),
            certificate_sha256: certificate_fingerprint(&server_identity.certificate_chain_der[0]),
            ..NodeMetadata::default()
        };
        let client = MtlsRpcClient::new(client_identity.clone()).unwrap();

        assert_eq!(
            client.request(&target, b"raft".to_vec()).await.unwrap(),
            b"raft"
        );

        let attacker = MtlsRpcClient::new(test_identity(3, &ca, &ca_key)).unwrap();
        assert!(attacker.request(&target, b"raft".to_vec()).await.is_err());

        let mut wrong_target = target;
        wrong_target.certificate_sha256 = [0; 32];
        assert!(client
            .request(&wrong_target, b"raft".to_vec())
            .await
            .is_err());
        server.shutdown().await.unwrap();
    }

    #[test]
    fn snapshot_assembler_keeps_transfers_apart_and_rejects_gaps() {
        let assembler = SnapshotAssembler::default();
        assert_eq!(assembler.receive("a", 0, vec![1, 2], false), Ok(None));
        assert_eq!(assembler.receive("b", 0, vec![9], false), Ok(None));
        assert_eq!(
            assembler.receive("a", 2, vec![3], true),
            Ok(Some(vec![1, 2, 3]))
        );
        // A gap drops the transfer; the sender has to restart it under a new id.
        assert!(assembler.receive("b", 5, vec![0], false).is_err());
        assert!(assembler.receive("b", 1, vec![0], true).is_err());
        // A transfer cannot start in the middle.
        assert!(assembler.receive("c", 4, vec![0], false).is_err());
        assert_eq!(
            assembler.receive("d", 0, Vec::new(), true),
            Ok(Some(Vec::new()))
        );
    }

    #[test]
    fn snapshot_assembler_releases_abandoned_transfers() {
        let assembler = SnapshotAssembler::default();
        let start = Instant::now();
        assembler
            .receive_at(start, "abandoned", 0, vec![0; 1024], false)
            .unwrap();
        assert_eq!(assembler.staged_bytes(), 1024);
        // Still within the idle window: kept, and the transfer can continue.
        assembler.expire_idle_at(start + SNAPSHOT_IDLE_TIMEOUT / 2);
        assert_eq!(assembler.staged_bytes(), 1024);
        // Past the idle window with no further chunk: released without any new transfer.
        assembler.expire_idle_at(start + SNAPSHOT_IDLE_TIMEOUT);
        assert_eq!(assembler.staged_bytes(), 0);
        assert!(assembler
            .receive_at(
                start + SNAPSHOT_IDLE_TIMEOUT,
                "abandoned",
                1024,
                vec![0],
                true
            )
            .is_err());
        // A chunk refreshes the deadline, so a slow but live transfer is not dropped.
        assembler
            .receive_at(start, "live", 0, vec![1], false)
            .unwrap();
        let later = start + SNAPSHOT_IDLE_TIMEOUT - Duration::from_secs(1);
        assembler
            .receive_at(later, "live", 1, vec![2], false)
            .unwrap();
        assembler.expire_idle_at(start + SNAPSHOT_IDLE_TIMEOUT + Duration::from_secs(1));
        assert_eq!(
            assembler.receive_at(later, "live", 2, vec![3], true),
            Ok(Some(vec![1, 2, 3]))
        );
        // Never more than MAX_STAGED_SNAPSHOTS partial buffers at once.
        for id in ["x", "y", "z"] {
            assembler
                .receive_at(start, id, 0, vec![0; 10], false)
                .unwrap();
        }
        assert_eq!(assembler.staged_bytes(), 10 * MAX_STAGED_SNAPSHOTS);
    }

    /// Receives chunked snapshots over the real mTLS transport and answers like a node does.
    struct SnapshotSink {
        assembler: SnapshotAssembler,
        received: std::sync::Mutex<Option<(Vec<u8>, usize)>>,
        chunks: std::sync::atomic::AtomicUsize,
    }

    impl RpcHandler for SnapshotSink {
        fn handle(
            &self,
            payload: Vec<u8>,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send + '_>> {
            Box::pin(async move {
                let request: ControlRpcRequest =
                    bincode::deserialize(&payload).map_err(|error| error.to_string())?;
                let ControlRpcRequest::Raft(RaftRpcRequest::InstallSnapshotChunk {
                    transfer_id,
                    offset,
                    data,
                    finish,
                }) = request
                else {
                    return Err("unexpected request".to_string());
                };
                let chunks = self
                    .chunks
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                let response =
                    match self
                        .assembler
                        .receive(&transfer_id, offset, data, finish.is_some())
                    {
                        Err(reason) => RaftRpcResponse::SnapshotChunkRejected(reason),
                        Ok(None) => RaftRpcResponse::SnapshotChunkAccepted,
                        Ok(Some(bytes)) => {
                            let finish = finish.unwrap();
                            *self.received.lock().unwrap() = Some((bytes, chunks));
                            RaftRpcResponse::InstallFullSnapshot(Ok(SnapshotResponse::new(
                                finish.vote,
                            )))
                        }
                    };
                bincode::serialize(&ControlRpcResponse::Raft(response))
                    .map_err(|error| error.to_string())
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn snapshot_larger_than_one_rpc_frame_is_sent_in_chunks() {
        let (ca, ca_key) = test_ca();
        let server_identity = test_identity(1, &ca, &ca_key);
        let client_identity = test_identity(2, &ca, &ca_key);
        let registry = PeerIdentityRegistry::new();
        registry.register(NodeMetadata {
            node_id: 2,
            certificate_sha256: certificate_fingerprint(&client_identity.certificate_chain_der[0]),
            ..NodeMetadata::default()
        });
        let sink = Arc::new(SnapshotSink {
            assembler: SnapshotAssembler::default(),
            received: std::sync::Mutex::new(None),
            chunks: std::sync::atomic::AtomicUsize::new(0),
        });
        let server = MtlsRpcServer::start(
            "127.0.0.1:0",
            server_identity.clone(),
            registry,
            Arc::clone(&sink) as Arc<dyn RpcHandler>,
        )
        .await
        .unwrap();
        let target = NodeMetadata {
            node_id: 1,
            raft_addr: server.local_addr().to_string(),
            certificate_sha256: certificate_fingerprint(&server_identity.certificate_chain_der[0]),
            ..NodeMetadata::default()
        };
        let mut factory = MtlsRaftNetworkFactory::new(client_identity).unwrap();
        let mut network = factory.new_client(1, &target).await;

        // 2.5x the RPC frame limit, with a pattern so misordered chunks would be caught.
        let data: Vec<u8> = (0..(MAX_RPC_BYTES * 5 / 2))
            .map(|index| (index % 251) as u8)
            .collect();
        let vote = openraft::Vote::new_committed(2, 1);
        let snapshot = openraft::Snapshot {
            meta: openraft::SnapshotMeta {
                last_log_id: None,
                last_membership: Default::default(),
            },
            snapshot: std::io::Cursor::new(data.clone()),
        };
        let response = network
            .full_snapshot(
                vote,
                snapshot,
                std::future::pending(),
                RPCOption::new(Duration::from_secs(30)),
            )
            .await
            .unwrap();
        assert_eq!(response.vote, vote);
        let (received, chunks) = sink.received.lock().unwrap().take().unwrap();
        assert_eq!(received.len(), data.len());
        assert!(received == data);
        assert_eq!(chunks, data.len().div_ceil(SNAPSHOT_CHUNK_BYTES));
        assert!(chunks > 1);
        server.shutdown().await.unwrap();
    }

    #[test]
    fn mtls_factory_implements_openraft_network_traits() {
        fn assert_factory<
            T: openraft::RaftNetworkFactory<crate::control::types::ControlTypeConfig>,
        >() {
        }
        fn assert_network<T: openraft::RaftNetworkV2<crate::control::types::ControlTypeConfig>>() {}

        assert_factory::<MtlsRaftNetworkFactory>();
        assert_network::<MtlsRaftNetwork>();
    }
}
