use super::*;

fn request(id: &str, message: &Message, wait: Duration) -> io::Result<UnixStream> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(fsio::invalid("invalid instance identity"));
    }
    let mut stream = connect(&activation_path(id), TIMEOUT)?;
    // Both limits before the request: macOS refuses them on a socket whose peer has answered and closed.
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
    stream.write_all(b"EVB1")?;
    write(&mut stream, message)?;
    Ok(stream)
}

pub(crate) fn probe(id: &str) -> io::Result<Status> {
    let status: Status = read(&mut request(id, &Message::Probe, TIMEOUT)?)?;
    if status.owner.id != id {
        return Err(fsio::invalid("another owner"));
    }
    Ok(status)
}

impl Batch {
    pub(crate) fn new(paths: &[PathBuf], combine: bool) -> Self {
        Self {
            id: fsio::random_hex(16),
            urls: paths
                .iter()
                .map(|path| {
                    url::Url::from_file_path(path)
                        .map(String::from)
                        .unwrap_or_default()
                })
                .collect(),
            combine,
        }
    }
}

impl Peer {
    pub(crate) fn confirm(&self, profile: &Path) -> io::Result<()> {
        if read::<bool>(&mut request(
            &self.id,
            &Message::Confirm(self.clone()),
            TIMEOUT,
        )?)? && fs::read_to_string(profile.join("native-usable"))? == self.receipt()
            && fs::read_to_string(profile.join("native-instance"))? == self.id
            && probe(&self.id)?.owner == *self
        {
            return Ok(());
        }
        Err(fsio::invalid("unconfirmed owner"))
    }

    pub(in crate::application::instance) fn submit(
        &self,
        batch: &Batch,
        wait: Duration,
    ) -> io::Result<UnixStream> {
        request(
            &self.id,
            &Message::Deliver {
                owner: self.clone(),
                batch: batch.clone(),
                expires: now() + wait.as_millis() as u64,
            },
            wait,
        )
    }

    pub(crate) fn send(&self, batch: &Batch, wait: Duration) -> io::Result<Answer> {
        read(&mut self.submit(batch, wait)?)
    }
}
