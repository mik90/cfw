use std::io::Write;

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

pub struct GeneratedRustField {
    pub identifier: String,
    pub rust_type: String,
}

pub struct GeneratedRustStruct {
    pub name: String,
    pub derives: Vec<String>,
    pub fields: Vec<GeneratedRustField>,
}

impl GeneratedRustStruct {
    pub fn to_buffer(&self, mut writer: impl Write) -> std::io::Result<()> {
        // Derives
        writer.write_fmt(format_args!("#[derive({})]\n", self.derives.join(",")))?;
        // Struct declaration
        writer.write_fmt(format_args!("{} {{\n", self.name))?;

        for field in &self.fields {
            writer.write_fmt(format_args!("{}: {},\n", field.identifier, field.rust_type))?;
        }

        // Struct declaration end
        writer.write_fmt(format_args!("}}\n"))?;

        Ok(())
    }
}
