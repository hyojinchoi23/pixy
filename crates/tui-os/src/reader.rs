pub enum Read {
    Bytes(Vec<u8>),
    Text(String),
    Idle,
    Eof,
}
