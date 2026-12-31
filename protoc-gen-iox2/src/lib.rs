pub struct CustomIox2Options<'a> {
    // Dynamic field option message, could sync this in code but prost
    // doesn't support extending options so it's a bit harder
    // We could generate a prost type and then transcode it
    message: &'a prost_reflect::DynamicMessage,
}

pub enum Iox2IntegerWidth {
    Width8,
    Width16,
}

impl<'a> CustomIox2Options<'a> {
    pub fn new(message: &'a prost_reflect::DynamicMessage) -> Self {
        Self { message }
    }

    pub fn iox2_capacity(&self) -> Option<u32> {
        self.message
            .get_field_by_name("capacity")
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
    // TODO Message
    // TODO enum
}

#[derive(Default)]
pub struct GeneratedRustField<'a> {
    pub identifier: &str,
    pub rust_type: String,
}

pub struct GeneratedRustStruct<'a> {
    pub name: String,
    pub derives: Vec<&'static str>,
    pub repr: &'static str,
    pub fields: Vec<GeneratedRustField<'a>>,
}

impl<'a> GeneratedRustStruct<'_> {
    pub fn new(name: &str) -> Self {
        GeneratedRustStruct {
            name: name.to_string(),
            derives: vec!["Debug", "ZeroCopySend", "Send", "Sync", "'static"],
            repr: "C",
            fields: vec![],
        }
    }
}

impl<'a> std::fmt::Display for GeneratedRustStruct<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("#[derive({})]\n", self.derives.join(",")));
        f.write_fmt(format_args!("#[repr({})]\n", self.repr));
        // Start struct declaration
        f.write_fmt(format_args!("pub struct {} {{\n", self.name));

        for field in &self.fields {
            f.write_fmt(format_args!("{}: {},\n", field.identifier, field.rust_type));
        }

        // Struct declaration end
        f.write_fmt(format_args!("}}\n"));

        Ok(())
    }
}

#[derive(Default)]
pub struct GeneratedRustOutput {
    pub proto_file: String,
    pub extra_options: String,
    pub structs: Vec<GeneratedRustStruct>,
}

impl std::fmt::Display for GeneratedRustOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("// Generated from {}\n", self.proto_file));
        f.write_fmt(format_args!("// Options {}\n\n", self.extra_options));

        for generated_struct in &self.structs {
            f.write_fmt(format_args!("{}", generated_struct));
        }

        Ok(())
    }
}
