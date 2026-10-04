use std::{fs, path::PathBuf};

/// Keep test data on the home filesystem so cleanup can move it to trash atomically.
pub struct TestDirectory(pub PathBuf);

impl TestDirectory {
    pub fn new() -> Self {
        let home = dirs::home_dir().expect("home directory");
        let path = home.join(format!(".sparrow-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let trash = dirs::home_dir().unwrap().join(".local/share/Trash/files");
        fs::create_dir_all(&trash).unwrap();
        let destination = trash.join(format!("sparrow-test-{}", uuid::Uuid::new_v4()));
        fs::rename(&self.0, destination).unwrap();
    }
}
