use planner_execution::probe;

fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|arg| arg == "--probe-ui").is_some() {
        if args.peek().is_some_and(|arg| arg == "--help") {
            println!("{}", probe::USAGE);
            return;
        }
        let command = match probe::parse(args) {
            Ok(command) => command,
            Err(error) => {
                eprintln!("{error}\n{}", probe::USAGE);
                std::process::exit(2);
            }
        };
        if let Err(error) = probe::run(command) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let (request, event_pipe) = match planner_runtime::worker::parse_launch_arguments(args) {
        Ok(arguments) => arguments,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if let Err(error) = planner_execution::worker::worker_main(&request, &event_pipe) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
