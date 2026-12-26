pub fn validate_username(username: &str) -> Result<(), &'static str> {
    if username.len() < 3 {
        return Err("Username must be at least 3 characters");
    }
    if username.len() > 32 {
        return Err("Username must be at most 32 characters");
    }
    if !username
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Username can only contain letters, numbers, underscores, and hyphens");
    }
    Ok(())
}

pub fn validate_email(email: &str) -> Result<(), &'static str> {
    if !email.contains('@') {
        return Err("Invalid email address");
    }
    if email.len() > 255 {
        return Err("Email too long");
    }
    Ok(())
}

pub fn validate_password(password: &str) -> Result<(), &'static str> {
    if password.len() < 8 {
        return Err("Password must be at least 8 characters");
    }
    if password.len() > 128 {
        return Err("Password too long");
    }
    Ok(())
}

pub fn validate_filename(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("Filename cannot be empty");
    }
    if name.len() > 255 {
        return Err("Filename too long");
    }
    // Backslash is an ordinary character on Linux and macOS, where synced files
    // may well contain it.
    if name.contains('/') || name.contains('\0') {
        return Err("Filename contains invalid characters");
    }
    if name == "." || name == ".." {
        return Err("Invalid filename");
    }
    Ok(())
}

pub fn validate_folder_name(name: &str) -> Result<(), &'static str> {
    validate_filename(name)
}

/// A name to try when `name` is taken: "foo.txt" becomes "foo (1).txt", and
/// "foo (1).txt" becomes "foo (2).txt". Only files have an extension to keep at
/// the end; the dot of ".bashrc" does not start one.
pub fn next_free_name(name: &str, is_folder: bool) -> String {
    let split = if is_folder { None } else { name.rfind('.') };
    let (base, ext) = match split {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    let numbered = base
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .and_then(|(stem, n)| Some((stem, n.parse::<u32>().ok()?.checked_add(1)?)));
    match numbered {
        Some((stem, n)) => format!("{stem} ({n}){ext}"),
        None => format!("{base} (1){ext}"),
    }
}

pub fn format_bytes(bytes: i64) -> String {
    const KB: i64 = 1024;
    const MB: i64 = KB * 1024;
    const GB: i64 = MB * 1024;
    const TB: i64 = GB * 1024;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::next_free_name;

    #[test]
    fn free_names_keep_the_extension() {
        for (name, is_folder, expected) in [
            ("foo.txt", false, "foo (1).txt"),
            ("foo (1).txt", false, "foo (2).txt"),
            ("notes", false, "notes (1)"),
            (".bashrc", false, ".bashrc (1)"),
            ("a (b).txt", false, "a (b) (1).txt"),
            ("Release 1.2", true, "Release 1.2 (1)"),
            ("Release 1.2 (9)", true, "Release 1.2 (10)"),
        ] {
            assert_eq!(next_free_name(name, is_folder), expected);
        }
    }
}
