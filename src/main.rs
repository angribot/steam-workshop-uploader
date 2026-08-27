use std::{env, sync::mpsc, thread, time::Duration};

use steamworks::{AppId, Client, PublishedFileId};

const HELP: &str = "Usage: steam-workshop-tagger APP_ID WORKSHOP_ID TAG...\n\n\
Replace the tags of a Steam Workshop item.\n\n\
Arguments:\n\
  APP_ID       Steam application ID\n\
  WORKSHOP_ID  Steam Workshop item ID\n\
  TAG...       Tags to apply to the item\n\n\
Options:\n\
  -h, --help   Show this help message\n\n\
Example:\n\
  steam-workshop-tagger 322330 2521851770 item environment\n";

fn print_error(message: &str) -> ! {
    eprintln!("error: {message}\n");
    eprint!("{HELP}");
    std::process::exit(2);
}

fn parse_id<T>(value: &str, name: &str) -> T
where
    T: std::str::FromStr + PartialEq + From<u8>,
{
    value
        .parse()
        .ok()
        .filter(|id| *id != T::from(0))
        .unwrap_or_else(|| print_error(&format!("{name} must be a non-zero unsigned integer")))
}

fn main() {
    let mut args = env::args().skip(1);
    let Some(first_arg) = args.next() else {
        print!("{HELP}");
        return;
    };

    if first_arg == "-h" || first_arg == "--help" {
        print!("{HELP}");
        return;
    }

    if first_arg.starts_with('-') {
        print_error(&format!("unrecognized option '{first_arg}'"));
    }

    let app_id = parse_id::<u32>(&first_arg, "APP_ID");
    let workshop_arg = args
        .next()
        .unwrap_or_else(|| print_error("missing WORKSHOP_ID"));
    let workshop_id = parse_id::<u64>(&workshop_arg, "WORKSHOP_ID");
    let tags = args.collect::<Vec<_>>();

    let client = Client::init_app(app_id).unwrap();
    let (sender, receiver) = mpsc::channel();

    let _update = client
        .ugc()
        .start_item_update(AppId(app_id), PublishedFileId(workshop_id))
        .tags(tags, false)
        .submit(None, move |result| sender.send(result).unwrap());

    loop {
        client.run_callbacks();

        if let Ok(result) = receiver.try_recv() {
            let (published_file_id, needs_legal_agreement) = result.unwrap();
            assert!(!needs_legal_agreement);
            println!("Updated tags for Workshop item {}", published_file_id.0);
            break;
        }

        thread::sleep(Duration::from_millis(100));
    }
}
