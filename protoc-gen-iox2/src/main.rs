mod generated_types;

use anyhow::anyhow;
use prost::Message;
use prost_types::compiler;
use std::io::{self, Read, Write};

use crate::generated_types::{enum_proto_to_rust_type, CustomIox2Options, GeneratedRustField};

/// Lets us decode a proto file without dropping custom options
#[derive(prost::Message)]
struct RawCodeGeneratorRequest {
    // tag 15 is the proto file in the raw request
    #[prost(bytes = "vec", repeated, tag = "15")]
    proto_file: Vec<Vec<u8>>,
}

fn iox2_field_options(
    field_descriptor: &prost_reflect::FieldDescriptor,
    maybe_iox2_extensions: &Option<prost_reflect::ExtensionDescriptor>,
) -> Option<CustomIox2Options> {
    let field_options = field_descriptor.options();

    let iox2_extensions = match maybe_iox2_extensions {
        Some(v) => v,
        None => return None,
    };

    if !field_options.has_extension(iox2_extensions) {
        return None;
    }

    let field_extension = field_options.get_extension(iox2_extensions);

    if let prost_reflect::Value::Message(iox2_extension) = field_extension.as_ref() {
        // TODO this could be a borrow, somehow
        Some(generated_types::CustomIox2Options::new(
            iox2_extension.clone(),
        ))
    } else {
        None
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut buffer = Vec::new();
    eprintln!("Running");
    io::stdin().read_to_end(&mut buffer)?;

    let codegen_request = compiler::CodeGeneratorRequest::decode(buffer.as_slice())?;
    let raw_codegen_request = RawCodeGeneratorRequest::decode(buffer.as_slice())?;

    let extra_options = codegen_request.parameter.unwrap_or_default();

    let mut descriptor_pool = prost_reflect::DescriptorPool::new();
    for proto_file in &raw_codegen_request.proto_file {
        descriptor_pool.decode_file_descriptor_proto(proto_file.as_slice())?;
    }

    let mut codegen_response = compiler::CodeGeneratorResponse::default();

    // declare proto3 support
    codegen_response.supported_features =
        Some(compiler::code_generator_response::Feature::Proto3Optional as u64);

    let maybe_iox2_extensions = descriptor_pool.get_extension_by_name("cfw.iox2.options");

    for proto_file in &codegen_request.file_to_generate {
        let mut rust_output =
            generated_types::GeneratedRustOutput::new(proto_file.as_str(), extra_options.as_str());

        let Some(file_descriptor) = descriptor_pool.get_file_by_name(proto_file) else {
            return Err(anyhow!("Missing file descriptor for {proto_file}").into());
        };

        rust_output
            .imports
            .insert("::iceoryx2::prelude::ZeroCopySend");
        rust_output.imports.insert("::std::fmt::Debug");

        for enum_descriptor in file_descriptor.enums() {
            let generated_enum = enum_proto_to_rust_type(&enum_descriptor)?;
            rust_output.enums.push(generated_enum);
        }
        for message in file_descriptor.messages() {
            let message_name = message.name();

            let mut rust_fields: Vec<generated_types::GeneratedRustField> = vec![];

            for field_descriptor in message.fields() {
                let maybe_iox2_field_options =
                    iox2_field_options(&field_descriptor, &maybe_iox2_extensions);

                let rust_type = generated_types::proto_to_rust_type(
                    &field_descriptor,
                    &maybe_iox2_field_options,
                )?;

                match rust_type {
                    generated_types::RustType::Primitive(v) => {
                        rust_fields.push(GeneratedRustField {
                            identifier: field_descriptor.name().to_string(),
                            rust_type: v.to_string(),
                        });
                    }
                    generated_types::RustType::String(capacity) => {
                        rust_output
                            .imports
                            .insert("::iceoryx2_bb_container::string::StaticString");
                        rust_fields.push(GeneratedRustField {
                            identifier: field_descriptor.name().to_string(),
                            rust_type: format!(
                                "::iceoryx2_bb_container::string::StaticString<{}>",
                                capacity
                            ),
                        });
                    }
                    generated_types::RustType::Bytes(capacity) => {
                        rust_output
                            .imports
                            .insert("::iceoryx2_bb_container::vector::StaticVec");
                        rust_fields.push(GeneratedRustField {
                            identifier: field_descriptor.name().to_string(),
                            rust_type: format!(
                                "::iceoryx2_bb_container::vector::StaticVec<u8, {}>",
                                capacity
                            ),
                        });
                    }
                    generated_types::RustType::Message(_submessage_fields) => {
                        todo!("Submessages not handled yet")
                    }
                    generated_types::RustType::Enum(_generated_enum) => {
                        todo!("Enums inside of message bodies are unsupported")
                    }
                };
            }

            rust_output
                .structs
                .push(generated_types::GeneratedRustStruct::new(
                    &format!("{}Iox2", message_name),
                    rust_fields,
                ));
        }

        codegen_response
            .file
            .push(compiler::code_generator_response::File {
                name: Some(format!("{}.iox2.rs", proto_file.trim_end_matches(".proto"))),
                content: Some(format!("{}", rust_output)),
                ..Default::default()
            });
    }

    let response_byte_buffer = codegen_response.encode_to_vec();
    io::stdout().write_all(&response_byte_buffer)?;
    Ok(())
}
