use std::path::PathBuf;
pub struct Temporary(pub PathBuf);
impl Temporary {
    pub fn new() -> Self {
        let path =
            PathBuf::from("/tmp").join(format!("lycarplay-wireless-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("create isolated wireless test directory");
        Self(path)
    }
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("remove wireless fixture {}: {error:?}", self.0.display());
        }
    }
}
