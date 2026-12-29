use prost::Message;
use prost_types::compiler;
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut buffer = Vec::new();
    eprintln!("Running");
    io::stdin().read_to_end(&mut buffer)?;

    let codegen_request = compiler::CodeGeneratorRequest::decode(&buffer[..])?;

    let extra_options = codegen_request.parameter.unwrap_or_default();

    let mut codegen_response = compiler::CodeGeneratorResponse::default();

    // declare proto3 support
    codegen_response.supported_features =
        Some(compiler::code_generator_response::Feature::Proto3Optional as u64);

    for proto_file in &codegen_request.proto_file {
        let filename = proto_file.name();

        if !codegen_request
            .file_to_generate
            .contains(&filename.to_string())
        {
            // Proto file was not requested for generation
            continue;
        }

        let mut output = String::new();
        output.push_str(&format!("// Generated from {}\n", filename));
        output.push_str(&format!("// Options {}\n\n", extra_options));

        for message in &proto_file.message_type {
            let message_name = message.name();
            output.push_str(&format!("pub struct {}Iox2;\n", message_name));
        }

        codegen_response
            .file
            .push(compiler::code_generator_response::File {
                name: Some(format!("{}.iox2.rs", filename.trim_end_matches(".proto"))),
                content: Some(output),
                ..Default::default()
            });
    }

    let response_byte_buffer = codegen_response.encode_to_vec();
    io::stdout().write_all(&response_byte_buffer)?;
    Ok(())
}
