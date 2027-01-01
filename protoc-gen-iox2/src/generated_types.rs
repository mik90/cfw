use anyhow::Context;
use heck::ToUpperCamelCase;
use std::{collections::HashSet, vec};

pub fn iox2_options_for_field(
    field_descriptor: &prost_reflect::FieldDescriptor,
    maybe_iox2_extensions: &Option<prost_reflect::ExtensionDescriptor>,
) -> Option<CustomIox2Options> {
    let field_options = field_descriptor.options();

    let iox2_extensions = maybe_iox2_extensions.as_ref()?;

    if !field_options.has_extension(iox2_extensions) {
        return None;
    }

    let field_extension = field_options.get_extension(iox2_extensions);

    if let prost_reflect::Value::Message(iox2_extension) = field_extension.as_ref() {
        // TODO this could be a borrow, somehow
        Some(CustomIox2Options::new(iox2_extension.clone()))
    } else {
        None
    }
}

pub fn enum_proto_to_rust_type(
    enum_descriptor: &prost_reflect::EnumDescriptor,
) -> anyhow::Result<GeneratedRustEnum> {
    let mut enumerators: Vec<(String, i32)> = vec![];

    let enum_name = enum_descriptor.name();
    for proto_enum_name in enum_descriptor.values() {
        let rust_enum_name = proto_enum_name.name().to_upper_camel_case();

        // Proto guidelines sya to prefix enum values with the name of the enum type
        // so this strips that extra noise from the codegen.
        let rust_enum_name = rust_enum_name
            .trim_prefix(
                // We suffix the enums with "Iox2", so we can get rid of that too
                enum_name.trim_suffix("Iox2"),
            )
            .to_string();

        let underyling_value = proto_enum_name.number();
        enumerators.push((rust_enum_name, underyling_value));
    }
    Ok(GeneratedRustEnum {
        name: enum_name.into(),
        enumerators,
    })
}

pub fn proto_to_rust_type(
    field_descriptor: &prost_reflect::FieldDescriptor,
    maybe_iox2_extension_descriptor: &Option<prost_reflect::ExtensionDescriptor>,
) -> anyhow::Result<RustType> {
    use prost_reflect::Kind as prost_field_type;

    let maybe_iox2_field_options =
        iox2_options_for_field(field_descriptor, maybe_iox2_extension_descriptor);

    let maybe_repeated_capacity: Option<u32> = if field_descriptor.is_list() {
        let options = maybe_iox2_field_options
            .as_ref()
            .context("Repeated types require custom iox2 options")?;
        let repeated_capacity = options
            .iox2_capacity()
            .context("Repeated types require a fixed capacity")?;
        Some(repeated_capacity)
    } else {
        None
    };

    let rust_field: RustType = match field_descriptor.kind() {
        prost_field_type::Double => RustType::Primitive("f64"),
        prost_field_type::Float => RustType::Primitive("f32"),
        prost_field_type::Int32 | prost_field_type::Sfixed32 | prost_field_type::Sint32 => {
            RustType::Primitive("i32")
        }
        prost_field_type::Int64 | prost_field_type::Sfixed64 | prost_field_type::Sint64 => {
            RustType::Primitive("i64")
        }
        prost_field_type::Uint64 | prost_field_type::Fixed64 => RustType::Primitive("u64"),
        prost_field_type::Uint32 | prost_field_type::Fixed32 => RustType::Primitive("u32"),
        prost_field_type::Bool => RustType::Primitive("bool"),
        prost_field_type::String => {
            let options = maybe_iox2_field_options
                .as_ref()
                .context("Container types (repeated/map) require custom iox2 options")?;

            if field_descriptor.is_list() {
                let element_capacity = options
                    .capacity_per_element()
                    .context("String types require a fixed capacity")?;
                RustType::String(element_capacity)
            } else {
                let capacity = options
                    .iox2_capacity()
                    .context("String types require a fixed capacity")?;
                RustType::String(capacity)
            }
        }
        prost_field_type::Message(message_descriptor) => {
            // TODO this is where maps would end up
            // TODO This doesn't handle messages declared in other modules
            let iox2_message_type = format!("{}Iox2", message_descriptor.name());
            RustType::Message(iox2_message_type)
        }
        prost_field_type::Bytes => {
            let options = maybe_iox2_field_options
                .as_ref()
                .context("Container types (repeated/map) require custom iox2 options")?;

            if field_descriptor.is_list() {
                let element_capacity = options
                    .capacity_per_element()
                    .context("Byte types require a fixed capacity")?;
                RustType::Bytes(element_capacity)
            } else {
                let capacity = options
                    .iox2_capacity()
                    .context("Byte types require a fixed capacity")?;
                RustType::Bytes(capacity)
            }
        }
        prost_field_type::Enum(e) => {
            let mut enumerators: Vec<(String, i32)> = vec![];
            for value in e.values() {
                enumerators.push((value.name().into(), value.number()));
            }
            RustType::Enum(GeneratedRustEnum {
                name: e.name().into(),
                enumerators,
            })
        }
    };

    // Wrap fields in repeated containers if requested
    match maybe_repeated_capacity {
        Some(c) => Ok(RustType::List {
            element: Box::new(rust_field),
            capacity: c,
        }),
        None => Ok(rust_field),
    }
}

pub struct CustomIox2Options {
    // Dynamic field option message, could sync this in code but prost
    // doesn't support extending options so it's a bit harder
    // We could generate a prost type and then transcode it
    message: prost_reflect::DynamicMessage,
}

pub enum Iox2IntegerWidth {
    Width8,
    Width16,
}

impl CustomIox2Options {
    pub fn new(message: prost_reflect::DynamicMessage) -> Self {
        Self { message }
    }

    pub fn iox2_capacity(&self) -> Option<u32> {
        self.message
            .get_field_by_name("capacity")
            .and_then(|value| value.as_u32())
    }

    /// Only relevant in a repeated list
    pub fn capacity_per_element(&self) -> Option<u32> {
        self.message
            .get_field_by_name("element")
            .and_then(|value| value.as_u32())
    }

    /// Only relevant in a map
    pub fn capacity_per_key(&self) -> Option<u32> {
        self.message
            .get_field_by_name("key")
            .and_then(|value| value.as_u32())
    }

    /// Only relevant in a map
    pub fn capacity_per_value(&self) -> Option<u32> {
        self.message
            .get_field_by_name("value")
            .and_then(|value| value.as_u32())
    }

    pub fn iox2_integer_width(&self) -> Option<Iox2IntegerWidth> {
        let maybe_enum_number = self
            .message
            .get_field_by_name("integer_width")
            .and_then(|value| value.as_enum_number());

        match maybe_enum_number {
            Some(8) => Some(Iox2IntegerWidth::Width8),
            Some(16) => Some(Iox2IntegerWidth::Width16),
            Some(_) | None => None,
        }
    }
}

pub enum RustType {
    Primitive(&'static str),
    /// String with capacity
    String(u32),
    /// Bytes with capacity
    Bytes(u32),
    /// Message type name as declared in our proto gen
    Message(String),
    /// Repeated types
    List {
        element: Box<RustType>,
        capacity: u32,
    },
    // Map type
    Map {
        key: Box<RustType>,
        value: Box<RustType>,
        capacity: u32,
    },
    Enum(GeneratedRustEnum),
}

pub struct GeneratedRustEnum {
    pub name: String,
    // TODO support any type of backing type
    pub enumerators: Vec<(String, i32)>,
}

impl std::fmt::Display for GeneratedRustEnum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("#[repr(i32)]\n")?;
        f.write_fmt(format_args!("pub enum {}Iox2 {{\n", self.name))?;

        for (name, integer) in &self.enumerators {
            f.write_fmt(format_args!("    {} = {},\n", name, integer))?;
        }
        f.write_str("}\n")?;

        Ok(())
    }
}

#[derive(Default)]
pub struct GeneratedRustField {
    pub identifier: String,
    pub rust_type: String,
}

pub struct GeneratedRustStruct {
    pub name: String,
    pub derives: Vec<&'static str>,
    pub repr: &'static str,
    pub fields: Vec<GeneratedRustField>,
}

impl GeneratedRustStruct {
    pub fn new(name: &str, fields: Vec<GeneratedRustField>) -> Self {
        GeneratedRustStruct {
            name: name.to_string(),
            derives: vec!["Debug", "ZeroCopySend"],
            repr: "C",
            fields,
        }
    }
}

impl std::fmt::Display for GeneratedRustStruct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.derives.is_empty() {
            f.write_fmt(format_args!("#[derive({})]\n", self.derives.join(", ")))?;
        }
        f.write_fmt(format_args!("#[repr({})]\n", self.repr))?;
        // Start struct declaration
        f.write_fmt(format_args!("pub struct {} {{\n", self.name))?;

        for field in &self.fields {
            f.write_fmt(format_args!(
                "    {}: {},\n",
                field.identifier, field.rust_type
            ))?;
        }

        // Struct declaration end
        f.write_fmt(format_args!("}}\n"))?;

        Ok(())
    }
}

pub struct GeneratedRustOutput {
    pub proto_file: String,
    pub extra_options: String,
    pub structs: Vec<GeneratedRustStruct>,
    pub enums: Vec<GeneratedRustEnum>,
    pub imports: HashSet<&'static str>,
}

impl GeneratedRustOutput {
    pub fn new(proto_file: &str, extra_options: &str) -> Self {
        GeneratedRustOutput {
            proto_file: proto_file.to_string(),
            extra_options: extra_options.to_string(),
            structs: vec![],
            enums: vec![],
            imports: HashSet::new(),
        }
    }
}

impl std::fmt::Display for GeneratedRustOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("//! Generated from {}\n", self.proto_file))?;
        if !self.extra_options.is_empty() {
            f.write_fmt(format_args!("//! Extra options {}\n\n", self.extra_options))?;
        } else {
            f.write_str("\n")?;
        }

        for import in &self.imports {
            f.write_fmt(format_args!("use {};\n", import))?;
        }
        f.write_str("\n")?;

        for e in &self.enums {
            f.write_fmt(format_args!("{}\n", e))?;
        }

        for s in &self.structs {
            f.write_fmt(format_args!("{}\n", s))?;
        }

        Ok(())
    }
}
