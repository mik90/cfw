use anyhow::bail;
use prost::Message;
use prost_types::compiler;
use std::io::{self, Read, Write};

enum RustField {
    Primitive(&'static str),
    // TODO Message
    // TODO enum
}

fn proto_to_rust_type(
    proto_type: prost_types::field_descriptor_proto::Type,
) -> anyhow::Result<RustField> {
    use prost_types::field_descriptor_proto::Type as prost_field_type;
    let rust_field: RustField = match proto_type {
        prost_field_type::Double => RustField::Primitive("f64"),
        prost_field_type::Float => RustField::Primitive("f32"),
        prost_field_type::Int32 | prost_field_type::Sfixed32 | prost_field_type::Sint32 => {
            RustField::Primitive("i32")
        }
        prost_field_type::Int64 | prost_field_type::Sfixed64 | prost_field_type::Sint64 => {
            RustField::Primitive("i64")
        }
        prost_field_type::Uint64 | prost_field_type::Fixed64 => RustField::Primitive("u64"),
        prost_field_type::Uint32 | prost_field_type::Fixed32 => RustField::Primitive("u32"),
        prost_field_type::Bool => RustField::Primitive("bool"),
        prost_field_type::String => todo!("Need to implement fixed capacity string"),
        prost_field_type::Group => bail!("Group is not supported"),
        prost_field_type::Message => todo!("Need to implement sub messages"),
        prost_field_type::Bytes => todo!("Need to implement fixed capacity byte vector"),
        prost_field_type::Enum => todo!("Need to implement enums of values"),
    };

    Ok(rust_field)
}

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

            let mut message_rust_struct = format!("pub struct {}Iox2 {{ \n", message_name);

            for field in &message.field {
                eprintln!("DEBUG: {}", message_name);
                eprintln!("DEBUG:   {:?}", field);
            }
            message_rust_struct.push('}');

            output.push_str(&message_rust_struct);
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
