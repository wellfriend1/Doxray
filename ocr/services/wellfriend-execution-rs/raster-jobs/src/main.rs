use std::io::{Read, Write};
use wellfriend_raster_jobs::{
    AIImageCommand, Command, Failure, InspectionCommand, WatermarkCommand, execute, execute_ai_image_command, execute_watermark_command,
    inspect, public_error,
};
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Request {
    AIImage(AIImageCommand),
    Watermark(WatermarkCommand),
    Inspection(InspectionCommand),
    Execution(Command),
}
fn main() {
    let result = (|| {
        if std::env::args_os().len() != 1 {
            return Err(Failure("INVALID_COMMAND"));
        }
        let mut input = Vec::new();
        std::io::stdin()
            .take(65537)
            .read_to_end(&mut input)
            .map_err(|_| Failure("INVALID_COMMAND"))?;
        if input.len() > 65536 {
            return Err(Failure("INVALID_COMMAND"));
        }
        let command: Request =
            serde_json::from_slice(&input).map_err(|_| Failure("INVALID_COMMAND"))?;
        match command {
            Request::AIImage(command) => serde_json::to_value(execute_ai_image_command(command)?)
                .map_err(|_| Failure("INVALID_NATIVE_OUTPUT")),
            Request::Watermark(command) => {
                serde_json::to_value(execute_watermark_command(command)?)
                    .map_err(|_| Failure("INVALID_NATIVE_OUTPUT"))
            }
            Request::Inspection(command) => {
                let report = inspect(command)?;
                Ok(serde_json::json!({"ok":true,"report":report}))
            }
            Request::Execution(command) => serde_json::to_value(execute(command)?)
                .map_err(|_| Failure("INVALID_NATIVE_OUTPUT")),
        }
    })();
    let result = match result {
        Ok(receipt) => receipt,
        Err(Failure(code)) => {
            let (code, message) = public_error(code);
            serde_json::json!({"ok":false,"errorCode":code,"errorMessage":message,"retryable":false})
        }
    };
    if let Ok(output) = serde_json::to_vec(&result) {
        if output.len() <= 65536 {
            let _ = std::io::stdout().write_all(&output);
        }
    }
}
