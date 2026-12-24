// Re-export validator for convenience
pub use validator::Validate;
pub use validator::ValidationErrors;

use crate::error::AppError;
use std::collections::HashMap;

/// Convert validator::ValidationErrors into our AppError::Validation format
pub fn into_app_error(errors: ValidationErrors) -> AppError {
    let mut error_map: HashMap<String, Vec<String>> = HashMap::new();
    // Translated here, where the error's code and params are; outside a request, a message that
    // is a key waits for the answer, and the rest is the English of before.
    let locale = crate::i18n::current();

    for (field, field_errors) in errors.field_errors() {
        let messages: Vec<String> = field_errors
            .iter()
            .map(|e| match &locale {
                Some(locale) => crate::i18n::validator_message(locale, &field, e),
                None => e
                    .message
                    .as_ref()
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| format!("Invalid value for {field}")),
            })
            .collect();
        error_map.insert(field.to_string(), messages);
    }

    AppError::Validation(error_map)
}

/// A `validator` rule for a required text field: refuses an empty value and one of only
/// spaces. `#[validate(custom(function = "rwfw_core::validation::not_blank", message = ".."))]`;
/// the scaffold of `rwfw generate` writes it on every required field.
pub fn not_blank(value: &str) -> Result<(), validator::ValidationError> {
    if value.trim().is_empty() {
        Err(validator::ValidationError::new("not_blank"))
    } else {
        Ok(())
    }
}

/// Reduce a field -> messages map to field -> first message, for rendering
/// inline form errors in templates (`{{ errors.title }}`).
pub fn first_messages(errors: HashMap<String, Vec<String>>) -> HashMap<String, String> {
    errors
        .into_iter()
        .map(|(field, messages)| {
            (
                field,
                messages
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "Invalid value".to_string()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Validate)]
    struct Named {
        #[validate(custom(
            function = "crate::validation::not_blank",
            message = "Name is required"
        ))]
        name: String,
    }

    #[test]
    fn not_blank_refuses_spaces_and_keeps_the_message() {
        for name in ["", "   "] {
            let AppError::Validation(errors) =
                into_app_error(Named { name: name.into() }.validate().unwrap_err())
            else {
                panic!("validation error");
            };
            assert_eq!(errors["name"], vec!["Name is required"]);
        }
        assert!(Named { name: "Ana".into() }.validate().is_ok());
    }
}
