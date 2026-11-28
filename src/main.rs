mod playing_session;

use std::{
    env,
    fmt::Display,
    fs,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use steam_vdf_parser::{Obj, parse_text};
use steamworks::{AppId, Client, PublishedFileId, PublishedFileVisibility};

const HELP: &str = "Usage: steam-workshop-uploader VDF_FILE\n\n\
Update a Steam Workshop item from a SteamCMD-style VDF file.\n\n\
Arguments:\n\
  VDF_FILE  Path to the Workshop item VDF file\n\n\
Options:\n\
  -h, --help     Show this help message\n\
  -V, --version  Show the version and the commit it was built from\n\n\
The VDF must contain non-zero appid and publishedfileid fields.\n";

const KNOWN_FIELDS: &[&str] = &[
    "appid",
    "publishedfileid",
    "contentfolder",
    "previewfile",
    "title",
    "description",
    "visibility",
    "metadata",
    "tags",
    "changenote",
];

struct WorkshopUpdate {
    app_id: u32,
    published_file_id: u64,
    content_folder: Option<PathBuf>,
    preview_file: Option<PathBuf>,
    title: Option<String>,
    description: Option<String>,
    visibility: Option<PublishedFileVisibility>,
    metadata: Option<String>,
    tags: Option<Vec<String>>,
    change_note: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Upload { vdf_path: PathBuf },
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Help),
        [argument] if argument == "-h" || argument == "--help" => Ok(Command::Help),
        [argument] if argument == "-V" || argument == "--version" => Ok(Command::Version),
        [vdf_path] => Ok(Command::Upload {
            vdf_path: PathBuf::from(vdf_path),
        }),
        _ => Err("expected exactly one VDF_FILE argument".to_owned()),
    }
}

fn print_error(message: impl AsRef<str>) -> ! {
    eprintln!("error: {}\n{}", message.as_ref(), HELP);
    std::process::exit(2);
}

fn parse_vdf(contents: &str) -> Result<WorkshopUpdate, String> {
    let vdf = parse_text(contents).map_err(|error| format!("could not parse VDF: {error}"))?;

    if vdf.key() != "workshopitem" {
        return Err(format!(
            "VDF root must be workshopitem, found {}",
            vdf.key()
        ));
    }

    let item = vdf
        .as_obj()
        .ok_or_else(|| "VDF workshopitem must contain an object".to_owned())?;

    for (key, _) in item.iter() {
        let key = key.as_ref();
        if !KNOWN_FIELDS.contains(&key) {
            eprintln!("warning: ignoring unsupported VDF field '{key}'");
        }
    }

    let app_id = required_string(item, "appid")?
        .parse::<u32>()
        .map_err(|_| "appid must be a non-zero unsigned integer".to_owned())?;
    if app_id == 0 {
        return Err("appid must be a non-zero unsigned integer".to_owned());
    }

    let published_file_id = required_string(item, "publishedfileid")?
        .parse::<u64>()
        .map_err(|_| "publishedfileid must be a non-zero unsigned integer".to_owned())?;
    if published_file_id == 0 {
        return Err("publishedfileid must be a non-zero unsigned integer".to_owned());
    }

    let content_folder = optional_string(item, "contentfolder")?.map(PathBuf::from);
    let preview_file = optional_string(item, "previewfile")?.map(PathBuf::from);
    let title = optional_string(item, "title")?.map(str::to_owned);
    let description = optional_string(item, "description")?.map(str::to_owned);
    let visibility = optional_string(item, "visibility")?
        .map(parse_visibility)
        .transpose()?;
    let metadata = optional_string(item, "metadata")?.map(str::to_owned);
    let tags = optional_tags(item)?;
    let change_note = optional_string(item, "changenote")?.map(str::to_owned);

    Ok(WorkshopUpdate {
        app_id,
        published_file_id,
        content_folder,
        preview_file,
        title,
        description,
        visibility,
        metadata,
        tags,
        change_note,
    })
}

fn required_string<'a>(item: &'a Obj<'a>, field: &str) -> Result<&'a str, String> {
    item.get(field)
        .ok_or_else(|| format!("VDF is missing required field '{field}'"))?
        .as_str()
        .ok_or_else(|| format!("VDF field '{field}' must be a string"))
}

fn optional_string<'a>(item: &'a Obj<'a>, field: &str) -> Result<Option<&'a str>, String> {
    item.get(field)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("VDF field '{field}' must be a string"))
        })
        .transpose()
}

fn optional_tags(item: &Obj<'_>) -> Result<Option<Vec<String>>, String> {
    let Some(value) = item.get("tags") else {
        return Ok(None);
    };
    let tags = value
        .as_obj()
        .ok_or_else(|| "VDF field 'tags' must be an object".to_owned())?;

    let mut indexed_tags = tags
        .iter()
        .map(|(key, value)| {
            let index = key
                .parse::<usize>()
                .map_err(|_| format!("VDF tag key '{key}' must be a non-negative integer"))?;
            let tag = value
                .as_str()
                .ok_or_else(|| format!("VDF tag '{key}' must be a string"))?
                .to_owned();
            Ok((index, tag))
        })
        .collect::<Result<Vec<_>, String>>()?;

    indexed_tags.sort_unstable_by_key(|(index, _)| *index);
    Ok(Some(indexed_tags.into_iter().map(|(_, tag)| tag).collect()))
}

fn parse_visibility(value: &str) -> Result<PublishedFileVisibility, String> {
    match value {
        "0" => Ok(PublishedFileVisibility::Public),
        "1" => Ok(PublishedFileVisibility::FriendsOnly),
        "2" => Ok(PublishedFileVisibility::Private),
        "3" => Ok(PublishedFileVisibility::Unlisted),
        _ => Err(format!(
            "VDF field 'visibility' must be 0, 1, 2, or 3, got '{value}'"
        )),
    }
}

fn validate_update(update: &WorkshopUpdate) -> Result<(), String> {
    for (field, value) in [
        ("title", update.title.as_deref()),
        ("description", update.description.as_deref()),
        ("metadata", update.metadata.as_deref()),
        ("changenote", update.change_note.as_deref()),
    ] {
        validate_c_string(field, value)?;
    }

    if let Some(tags) = &update.tags {
        for tag in tags {
            validate_c_string("tags", Some(tag))?;
            if tag.chars().count() > 255 {
                return Err("VDF tags must be at most 255 characters".to_owned());
            }
            if tag.contains(',') {
                return Err("VDF tags must not contain commas".to_owned());
            }
        }
    }

    validate_path("contentfolder", update.content_folder.as_deref(), false)?;
    validate_path("previewfile", update.preview_file.as_deref(), true)?;
    Ok(())
}

fn validate_c_string(field: &str, value: Option<&str>) -> Result<(), String> {
    if value.is_some_and(|value| value.as_bytes().contains(&0)) {
        return Err(format!(
            "VDF field '{field}' must not contain NUL characters"
        ));
    }
    Ok(())
}

fn validate_path(field: &str, path: Option<&Path>, require_file: bool) -> Result<(), String> {
    let Some(path) = path else {
        return Ok(());
    };
    if path.as_os_str().is_empty() {
        return Err(format!("VDF field '{field}' must not be empty"));
    }

    let canonical = fs::canonicalize(path)
        .map_err(|error| format!("VDF field '{field}' path '{}': {error}", path.display()))?;
    if require_file {
        if !canonical.is_file() {
            return Err(format!(
                "VDF field '{field}' path '{}' is not a file",
                path.display()
            ));
        }
    } else if !canonical.is_dir() {
        return Err(format!(
            "VDF field '{field}' path '{}' is not a directory",
            path.display()
        ));
    }
    Ok(())
}

fn run(vdf_path: &Path) -> Result<(), String> {
    let contents = fs::read_to_string(vdf_path)
        .map_err(|error| format!("could not read VDF '{}': {error}", vdf_path.display()))?;
    let update = parse_vdf(&contents)?;
    validate_update(&update)?;
    playing_session::ensure_account_not_playing_elsewhere()?;

    let client = Client::init_app(update.app_id)
        .map_err(|error| format!("could not initialize Steamworks: {error}"))?;
    if !client.user().logged_on() {
        return Err(
            "the local Steam client is not signed in to Steam; sign in and try again".to_owned(),
        );
    }
    let (sender, receiver) = mpsc::channel();

    let _watch = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut item_update = client.ugc().start_item_update(
            AppId(update.app_id),
            PublishedFileId(update.published_file_id),
        );

        if let Some(path) = &update.content_folder {
            item_update = item_update.content_path(path);
        }
        if let Some(path) = &update.preview_file {
            item_update = item_update.preview_path(path);
        }
        if let Some(title) = update.title.as_deref() {
            item_update = item_update.title(title);
        }
        if let Some(description) = update.description.as_deref() {
            item_update = item_update.description(description);
        }
        if let Some(visibility) = update.visibility {
            item_update = item_update.visibility(visibility);
        }
        if let Some(metadata) = update.metadata.as_deref() {
            item_update = item_update.metadata(metadata);
        }
        if let Some(tags) = &update.tags {
            item_update = item_update.tags(tags.clone(), false);
        }

        item_update.submit(update.change_note.as_deref(), move |result| {
            let _ = sender.send(result);
        })
    }))
    .map_err(|_| "Steamworks rejected one of the Workshop update fields".to_owned())?;

    loop {
        client.run_callbacks();

        match receiver.try_recv() {
            Ok(Ok((published_file_id, needs_legal_agreement))) => {
                if needs_legal_agreement {
                    return Err(format!(
                        "Workshop item {} requires accepting the Steam Workshop legal agreement",
                        published_file_id.0
                    ));
                }
                println!("Updated Workshop item {}", published_file_id.0);
                return Ok(());
            }
            Ok(Err(error)) => {
                return Err(update_failure_message(error, client.user().logged_on()));
            }
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(100)),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("Workshop update callback was disconnected".to_owned());
            }
        }
    }
}

fn update_failure_message(error: impl Display, signed_in: bool) -> String {
    if signed_in {
        format!("Workshop update failed: {error}")
    } else {
        format!(
            "Workshop update failed: {error}; the local Steam client was signed out during the \
             update, most often because this account started a game on another computer \
             (Steam logs it as 'Logged In Elsewhere'); close that game, sign in again, and retry"
        )
    }
}

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match parse_args(&args) {
        Ok(Command::Help) => print!("{HELP}"),
        Ok(Command::Version) => println!(
            "steam-workshop-uploader {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("GIT_DESCRIBE")
        ),
        Ok(Command::Upload { vdf_path }) => {
            if let Err(error) = run(&vdf_path) {
                eprintln!("error: {error}");
                std::process::exit(1);
            }
        }
        Err(message) => print_error(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_version_flag() {
        assert_eq!(parse_args(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse_args(&args(&["-V"])), Ok(Command::Version));
    }

    #[test]
    fn failure_while_signed_in_reports_the_steam_error() {
        assert_eq!(
            update_failure_message("generic failure", true),
            "Workshop update failed: generic failure"
        );
    }

    #[test]
    fn failure_after_sign_out_names_the_likely_cause() {
        assert_eq!(
            update_failure_message("generic failure", false),
            "Workshop update failed: generic failure; the local Steam client was signed out \
             during the update, most often because this account started a game on another \
             computer (Steam logs it as 'Logged In Elsewhere'); close that game, sign in \
             again, and retry"
        );
    }
}
