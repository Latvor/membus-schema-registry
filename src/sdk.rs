//! Thin adapter over the owner-published shared SDK. No KV framing here.
use crate::{registry::*, *};
use membus::client::{Ack, Attempt, Client, CommittedValue, Deadline, MutationRequest, Transport};

pub struct SdkStore<T: Transport> {
    client: Client<T>,
    pending: Option<Attempt>,
    uncertain: bool,
    read_identity: String,
    reads: u64,
}
impl<T: Transport> SdkStore<T> {
    pub fn new(client: Client<T>, read_identity: String) -> Result<Self> {
        if read_identity.is_empty() || read_identity.len() > 800 {
            return Err(Error::Invalid("read identity"));
        }
        Ok(Self {
            client,
            pending: None,
            uncertain: false,
            read_identity,
            reads: 0,
        })
    }
    /// Explicit reconnect retains the original attempt, epoch and retry horizon.
    pub fn replace_client(&mut self, client: Client<T>) {
        self.client = client;
    }
    pub fn pending(&self) -> Option<&Attempt> {
        self.pending.as_ref()
    }
    /// Caller decides to retry exactly this attempt. Epoch/horizon refusal stays pending.
    pub fn retry_pending(&mut self, d: Deadline) -> Result<u64> {
        let a = self
            .pending
            .as_mut()
            .ok_or(Error::Invalid("no pending attempt"))?;
        let result = self.client.mutate(a, d);
        match result {
            Ok(reply) => {
                self.pending = None;
                self.uncertain = false;
                Ok(reply.version)
            }
            Err(e @ membus::client::Error::Refused(_)) => {
                if self.uncertain {
                    // Refusing this retry does not settle the earlier send.
                    // Preserve both its token and the actual refusal cause.
                    Err(store_error(membus::client::Error::Uncertain {
                        epoch: a.epoch(),
                        operation_id: a.request().operation_id.clone(),
                        cause: Box::new(e),
                    }))
                } else {
                    self.pending = None;
                    Err(store_error(e))
                }
            }
            Err(e @ membus::client::Error::Uncertain { .. }) => {
                self.uncertain = true;
                Err(store_error(e))
            }
            Err(e) => {
                // A fresh attempt's local rejection is known unsent. A later
                // local rejection cannot settle an earlier uncertain send.
                if !self.uncertain {
                    self.pending = None;
                }
                Err(store_error(e))
            }
        }
    }
}
impl<T: Transport> Store for SdkStore<T> {
    fn get_many(&mut self, keys: &[String], d: Deadline) -> Result<Vec<Option<CommittedValue>>> {
        let n = self.client.negotiated();
        if n.max_batch == 0 {
            return Err(Error::Invalid("max_batch"));
        }
        let denom = n.max_value.saturating_add(32).max(1);
        let batch = ((n.max_frame.saturating_sub(2048)) / denom)
            .max(1)
            .min(n.max_batch);
        let mut out = vec![];
        for chunk in keys.chunks(batch) {
            self.reads = self
                .reads
                .checked_add(1)
                .ok_or(Error::Invalid("read counter"))?;
            let id = format!("{}:read:{}", self.read_identity, self.reads);
            let refs: Vec<_> = chunk.iter().map(String::as_str).collect();
            let values = self
                .client
                .get_many(NAMESPACE, &refs, &id, d)
                .map_err(store_error)?;
            for v in values.iter().flatten() {
                committed(v)?;
            }
            out.extend(values);
        }
        Ok(out)
    }
    fn get(&mut self, key: &str, d: Deadline) -> Result<Option<CommittedValue>> {
        self.reads = self
            .reads
            .checked_add(1)
            .ok_or(Error::Invalid("read counter"))?;
        let id = format!("{}:read:{}", self.read_identity, self.reads);
        let value = self
            .client
            .get(NAMESPACE, key, &id, d)
            .map_err(store_error)?;
        if let Some(v) = &value {
            committed(v)?;
        }
        Ok(value)
    }
    fn cas(
        &mut self,
        key: &str,
        expected: u64,
        bytes: &[u8],
        operation_id: &str,
        d: Deadline,
    ) -> Result<u64> {
        let request = MutationRequest {
            operation_id: operation_id.into(),
            namespace: NAMESPACE.into(),
            key: key.into(),
            value: bytes.into(),
            ack: Ack::Flush,
            expected: Some(expected),
        };
        if let Some(p) = &self.pending {
            if p.request() != &request {
                return Err(Error::Invalid("pending uncertain mutation: explicitly retry or reconcile before another mutation"));
            }
        } else {
            self.pending = Some(self.client.prepare(request).map_err(store_error)?);
            self.uncertain = false;
        }
        self.retry_pending(d)
    }
}
