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

const USAGE: &str = "\
Usage: steam-workshop-uploader [--dry-run] VDF_FILE

Update a Steam Workshop item from a SteamCMD-style VDF file.

Arguments:
  VDF_FILE         Path to the Workshop item VDF file

Options:
  --dry-run        Validate the VDF and print the planned update without contacting Steam
  -h, --help       Show this help message
  -V, --version    Show the version and the commit it was built from
";

const FIELDS: &[(&str, &str)] = &[
    ("appid", "Required. App ID the item belongs to"),
    (
        "publishedfileid",
        "Required. ID of the existing Workshop item",
    ),
    ("contentfolder", "Folder uploaded as the item content"),
    ("previewfile", "Preview image file"),
    ("title", "Item title"),
    ("description", "Item description"),
    (
        "visibility",
        "0 public, 1 friends-only, 2 private, 3 unlisted",
    ),
    ("metadata", "Developer metadata string"),
    (
        "tags",
        "Object of tags keyed by index, such as \"0\" \"tweak\"; replaces all tags",
    ),
    (
        "changenote",
        "Change note shown in the item's change history",
    ),
];

fn help() -> String {
    let mut help = format!("{USAGE}\nVDF fields, under the workshopitem root:\n");
    for (name, description) in FIELDS {
        help.push_str(&format!("  {name:<17}{description}\n"));
    }
    help.push_str(
        "\nOmitted fields stay unchanged. An empty title, description, metadata, tags, or\n\
         changenote is sent to Steam as empty.\n",
    );
    help
}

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
    DryRun { vdf_path: PathBuf },
    Upload { vdf_path: PathBuf },
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => return Ok(Command::Help),
        [argument] if argument == "-h" || argument == "--help" => return Ok(Command::Help),
        [argument] if argument == "-V" || argument == "--version" => {
            return Ok(Command::Version);
        }
        _ => {}
    }

    let dry_run = args.iter().any(|argument| argument == "--dry-run");
    match args
        .iter()
        .filter(|argument| *argument != "--dry-run")
        .collect::<Vec<_>>()
        .as_slice()
    {
        [vdf_path] if dry_run => Ok(Command::DryRun {
            vdf_path: PathBuf::from(vdf_path),
        }),
        [vdf_path] => Ok(Command::Upload {
            vdf_path: PathBuf::from(vdf_path),
        }),
        _ => Err("expected exactly one VDF_FILE argument".to_owned()),
    }
}

fn print_error(message: impl AsRef<str>) -> ! {
    eprintln!("error: {}\n{}", message.as_ref(), help());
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
        if !FIELDS.iter().any(|(name, _)| *name == key) {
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

const VISIBILITIES: [(&str, PublishedFileVisibility, &str); 4] = [
    ("0", PublishedFileVisibility::Public, "public"),
    ("1", PublishedFileVisibility::FriendsOnly, "friends-only"),
    ("2", PublishedFileVisibility::Private, "private"),
    ("3", PublishedFileVisibility::Unlisted, "unlisted"),
];

fn parse_visibility(value: &str) -> Result<PublishedFileVisibility, String> {
    VISIBILITIES
        .iter()
        .find(|(code, _, _)| *code == value)
        .map(|(_, visibility, _)| *visibility)
        .ok_or_else(|| {
            let codes = VISIBILITIES.map(|(code, _, _)| code).join(", ");
            format!("VDF field 'visibility' must be one of {codes}, got '{value}'")
        })
}

fn visibility_label(visibility: PublishedFileVisibility) -> String {
    VISIBILITIES
        .iter()
        .find(|(_, candidate, _)| *candidate == visibility)
        .map(|(code, _, name)| format!("{code} ({name})"))
        .expect("VISIBILITIES covers every PublishedFileVisibility")
}

fn dry_run_plan(update: &WorkshopUpdate) -> String {
    let fields = [
        (
            "contentfolder",
            update
                .content_folder
                .as_ref()
                .map(|path| path.display().to_string()),
        ),
        (
            "previewfile",
            update
                .preview_file
                .as_ref()
                .map(|path| path.display().to_string()),
        ),
        ("title", update.title.clone()),
        ("description", update.description.clone()),
        ("visibility", update.visibility.map(visibility_label)),
        ("metadata", update.metadata.clone()),
        ("tags", update.tags.as_ref().map(|tags| tags.join(", "))),
        ("changenote", update.change_note.clone()),
    ];

    let mut plan = format!(
        "Dry run, Steam was not contacted. Workshop item {} (App ID {}) would be updated with:\n",
        update.published_file_id, update.app_id
    );
    let mut unchanged = Vec::new();
    for (field, value) in fields {
        match value {
            None => unchanged.push(field),
            Some(value) if value.is_empty() => plan.push_str(&format!("{field}: (empty)\n")),
            Some(value) if value.contains('\n') => {
                plan.push_str(&format!("{field}:\n"));
                for line in value.lines() {
                    if !line.is_empty() {
                        plan.push_str("    ");
                    }
                    plan.push_str(line);
                    plan.push('\n');
                }
            }
            Some(value) => plan.push_str(&format!("{field}: {value}\n")),
        }
    }
    if !unchanged.is_empty() {
        plan.push_str(&format!("Unchanged: {}\n", unchanged.join(", ")));
    }
    plan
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

fn load_update(vdf_path: &Path) -> Result<WorkshopUpdate, String> {
    let contents = fs::read_to_string(vdf_path)
        .map_err(|error| format!("could not read VDF '{}': {error}", vdf_path.display()))?;
    let update = parse_vdf(&contents)?;
    validate_update(&update)?;
    Ok(update)
}

fn upload(update: &WorkshopUpdate) -> Result<(), String> {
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

fn exit_on_error(result: Result<(), String>) {
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match parse_args(&args) {
        Ok(Command::Help) => print!("{}", help()),
        Ok(Command::Version) => println!(
            "steam-workshop-uploader {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("GIT_DESCRIBE")
        ),
        Ok(Command::DryRun { vdf_path }) => {
            exit_on_error(load_update(&vdf_path).map(|update| print!("{}", dry_run_plan(&update))))
        }
        Ok(Command::Upload { vdf_path }) => {
            exit_on_error(load_update(&vdf_path).and_then(|update| upload(&update)));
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
    fn parses_help_and_no_arguments_as_help() {
        assert_eq!(parse_args(&args(&[])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["-h"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn rejects_anything_but_one_vdf() {
        assert!(parse_args(&args(&["a.vdf", "b.vdf"])).is_err());
        assert!(parse_args(&args(&["--version", "a.vdf"])).is_err());
        assert!(parse_args(&args(&["--help", "a.vdf"])).is_err());
    }

    #[test]
    fn parses_version_flag() {
        assert_eq!(parse_args(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse_args(&args(&["-V"])), Ok(Command::Version));
    }

    #[test]
    fn parses_dry_run_before_or_after_the_vdf() {
        let expected = Ok(Command::DryRun {
            vdf_path: PathBuf::from("item.vdf"),
        });
        assert_eq!(parse_args(&args(&["--dry-run", "item.vdf"])), expected);
        assert_eq!(parse_args(&args(&["item.vdf", "--dry-run"])), expected);
        assert_eq!(
            parse_args(&args(&["item.vdf"])),
            Ok(Command::Upload {
                vdf_path: PathBuf::from("item.vdf"),
            })
        );
    }

    #[test]
    fn rejects_dry_run_without_a_vdf() {
        assert!(parse_args(&args(&["--dry-run"])).is_err());
    }

    #[test]
    fn dry_run_plan_lists_set_empty_and_unchanged_fields() {
        let update = parse_vdf(
            r#""workshopitem"
{
    "appid" "322330"
    "publishedfileid" "1916988643"
    "title" "New title"
    "visibility" "2"
    "changenote" ""
}
"#,
        )
        .unwrap();
        assert_eq!(
            dry_run_plan(&update),
            "Dry run, Steam was not contacted. Workshop item 1916988643 (App ID 322330) \
             would be updated with:\n\
             title: New title\n\
             visibility: 2 (private)\n\
             changenote: (empty)\n\
             Unchanged: contentfolder, previewfile, description, metadata, tags\n"
        );
    }

    #[test]
    fn dry_run_plan_indents_multiline_values_and_orders_tags() {
        let update = parse_vdf(
            r#""workshopitem"
{
    "appid" "322330"
    "publishedfileid" "1916988643"
    "contentfolder" "/tmp/mod"
    "previewfile" "/tmp/preview.png"
    "title" "New title"
    "description" "Line one

Line two"
    "visibility" "0"
    "metadata" "meta"
    "tags"
    {
        "1" "tweak"
        "0" "language"
    }
    "changenote" "Version: 1.0"
}
"#,
        )
        .unwrap();
        assert_eq!(
            dry_run_plan(&update),
            "Dry run, Steam was not contacted. Workshop item 1916988643 (App ID 322330) \
             would be updated with:\n\
             contentfolder: /tmp/mod\n\
             previewfile: /tmp/preview.png\n\
             title: New title\n\
             description:\n    Line one\n\n    Line two\n\
             visibility: 0 (public)\n\
             metadata: meta\n\
             tags: language, tweak\n\
             changenote: Version: 1.0\n"
        );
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
