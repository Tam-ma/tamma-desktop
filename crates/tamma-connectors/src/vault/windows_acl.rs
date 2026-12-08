use std::{io, path::Path};

use windows_permissions::{
    constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation},
    wrappers, LocalBox, SecurityDescriptor,
};

/// Replace inherited permissions with a protected DACL granting full access to
/// the object's owner. Directory entries propagate to new files and subdirectories.
pub(super) fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    let descriptor: LocalBox<SecurityDescriptor> = if directory {
        "D:P(A;OICI;FA;;;OW)"
    } else {
        "D:P(A;;FA;;;OW)"
    }
    .parse()?;
    let acl = descriptor
        .dacl()
        .ok_or_else(|| io::Error::other("missing credential DACL"))?;
    wrappers::SetNamedSecurityInfo(
        path.as_os_str(),
        SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
        None,
        None,
        Some(acl),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{FileVault, Secret, SecretVault};
    use windows_permissions::Sid;

    #[test]
    fn credential_directories_and_files_grant_only_the_owner_access() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let vault = FileVault::open(root.clone()).unwrap();
        vault
            .stage("acct", 1, &Secret::new("fixture-acl-token-0001").unwrap())
            .unwrap();
        let owner_rights: LocalBox<Sid> = "S-1-3-4".parse().unwrap();
        for path in [&root, &root.join("acct"), &root.join("acct/cred-1.secret")] {
            let sd = wrappers::GetNamedSecurityInfo(
                path.as_os_str(),
                SE_FILE_OBJECT,
                SecurityInformation::Dacl,
            )
            .unwrap();
            let acl = sd.dacl().unwrap();
            assert_eq!(acl.len(), 1);
            assert_eq!(acl.get_ace(0).unwrap().sid(), Some(&*owner_rights));
        }
    }
}
