//! What the transaction-level writers other sessions' private Admin commands
//! join have in common (RC3-20, Customer 360; RC2-23; RC3-21 and the deletion
//! review, RC1-82): the typed refusal, the `{ previous, resulting }` pair a
//! Customer 360 action returns and the customer decision notice a writer
//! hands its caller to queue.
//!
//! Every writer takes the caller's connection (`&mut sqlx::PgConnection`)
//! inside the caller's transaction and never begins, commits or rolls back.
//! On `Err` the caller rolls back, as Prisma rolls back `$transaction` when
//! its callback throws: an `Err` can follow partial writes.

use serde_json::Value;

/// The TypeScript error class a refusal is thrown as; the caller answers with
/// the route's mapping for that class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// `PlatformCommandError`: `POST /api/admin/platform-workspaces/commands`
    /// answers `{ error: message }` with 409; an operation batch records the
    /// item as `REFUSED` with the message.
    PlatformCommand,
    /// `ProductAdminOperationError(message, status, code)`: the platform
    /// commands route answers 409 whatever its status; a batch item is `REFUSED`.
    ProductAdminOperation,
    /// `Customer360CommandError(message, status = 409)`: the Customer 360
    /// commands route answers `{ error, detail }` with `status`.
    Customer360Command,
    /// `CustomerToolLimitsError(code, message, status = 409)`: as above.
    CustomerToolLimits,
    /// `GovernanceCommandError(message, status: 409 | 422)`:
    /// `POST /api/admin/governance-workspaces/commands` answers `{ error: message }`
    /// with `status`.
    GovernanceCommand,
    /// `CustomerDeletionReviewError(code, message, status = 409)`: the
    /// Customer 360 `deletion-review` action answers `{ error, detail }` with
    /// `status`.
    CustomerDeletionReview,
    /// `AdministrationConfigurationError`, thrown by `assertCurrentOwner` when
    /// the actor is no longer the current owner, with status 403 and code
    /// `CONFIGURATION_OWNER_REQUIRED`. The platform command route answers
    /// `{ error: message }` with 409; the governance command route keeps the
    /// error's 403.
    AdministrationConfiguration,
}

impl ErrorClass {
    /// The TypeScript class name (`error.constructor.name`).
    pub fn name(self) -> &'static str {
        match self {
            ErrorClass::PlatformCommand => "PlatformCommandError",
            ErrorClass::ProductAdminOperation => "ProductAdminOperationError",
            ErrorClass::Customer360Command => "Customer360CommandError",
            ErrorClass::CustomerToolLimits => "CustomerToolLimitsError",
            ErrorClass::GovernanceCommand => "GovernanceCommandError",
            ErrorClass::CustomerDeletionReview => "CustomerDeletionReviewError",
            ErrorClass::AdministrationConfiguration => "AdministrationConfigurationError",
        }
    }
}

/// Why a writer did not complete.
#[derive(Debug)]
pub enum AdminTxError {
    /// A refusal the TypeScript throws as `class`, with its `code` (where the
    /// class has one), message and HTTP status.
    Refused {
        class: ErrorClass,
        code: Option<&'static str>,
        message: &'static str,
        status: u16,
    },
    /// A `ZodError` thrown inside the transaction (the route's 422 reply).
    Validation,
    /// Anything the route does not catch (a database error, a Prisma
    /// `…OrThrow` miss): Next answers an empty 500. The text is for logs.
    Unexpected(String),
}

impl AdminTxError {
    pub fn refused(class: ErrorClass, message: &'static str, status: u16) -> Self {
        AdminTxError::Refused {
            class,
            code: None,
            message,
            status,
        }
    }

    pub fn coded(
        class: ErrorClass,
        code: &'static str,
        message: &'static str,
        status: u16,
    ) -> Self {
        AdminTxError::Refused {
            class,
            code: Some(code),
            message,
            status,
        }
    }

    /// `new PlatformCommandError(message)`.
    pub fn platform(message: &'static str) -> Self {
        Self::refused(ErrorClass::PlatformCommand, message, 409)
    }

    /// `new GovernanceCommandError(message, 409)`.
    pub fn governance(message: &'static str) -> Self {
        Self::refused(ErrorClass::GovernanceCommand, message, 409)
    }

    /// `new ProductAdminOperationError(message, status, code)`.
    pub fn product_admin(code: &'static str, message: &'static str, status: u16) -> Self {
        Self::coded(ErrorClass::ProductAdminOperation, code, message, status)
    }

    /// `new CustomerDeletionReviewError(code, message, status)`.
    pub fn deletion_review(code: &'static str, message: &'static str, status: u16) -> Self {
        Self::coded(ErrorClass::CustomerDeletionReview, code, message, status)
    }

    /// The refusal's TypeScript class, when it is one.
    pub fn class(&self) -> Option<ErrorClass> {
        match self {
            AdminTxError::Refused { class, .. } => Some(*class),
            _ => None,
        }
    }

    /// The refusal's code (`ProductAdminOperationError`, `CustomerToolLimitsError`,
    /// `CustomerDeletionReviewError`), when it has one.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            AdminTxError::Refused { code, .. } => *code,
            _ => None,
        }
    }

    /// `new Customer360CommandError(message)` (409), the `reject`/`conflict` of the commands.
    pub fn customer360(message: &'static str) -> Self {
        Self::refused(ErrorClass::Customer360Command, message, 409)
    }

    /// The refusal's message, when it is one.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            AdminTxError::Refused { message, .. } => Some(message),
            _ => None,
        }
    }

    /// The refusal's HTTP status: 422 for `Validation`, 500 for `Unexpected`.
    pub fn status(&self) -> u16 {
        match self {
            AdminTxError::Refused { status, .. } => *status,
            AdminTxError::Validation => 422,
            AdminTxError::Unexpected(_) => 500,
        }
    }
}

impl std::fmt::Display for AdminTxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdminTxError::Refused {
                message, status, ..
            } => write!(f, "{status}: {message}"),
            AdminTxError::Validation => f.write_str("validation"),
            AdminTxError::Unexpected(cause) => f.write_str(cause),
        }
    }
}

impl std::error::Error for AdminTxError {}

impl From<sqlx::Error> for AdminTxError {
    fn from(error: sqlx::Error) -> Self {
        AdminTxError::Unexpected(error.to_string())
    }
}

pub type AdminTxResult<T> = Result<T, AdminTxError>;

/// A Customer 360 resource action's `{ previous, resulting }`: the audit row's
/// `metadata.previous` and `metadata.resulting` (`affected` is 1).
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceChange {
    pub previous: Value,
    pub resulting: Value,
}

/// The input of `queueCustomerDecision(tx, { user, action, reason, requestId,
/// occurredAt, detail })` that a writer's TypeScript queues inside its
/// transaction. The writer returns it and the caller queues it with its
/// customer decision writer, in the same transaction, right after the export
/// returns (the position TypeScript queues it at).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomerDecision {
    /// `user`: `{ id, email, name, customerId }`.
    pub user_id: String,
    pub email: String,
    pub name: Option<String>,
    pub customer_id: Option<String>,
    /// The notification policy key (`changes[action]`).
    pub action: &'static str,
    pub reason: String,
    pub request_id: String,
    pub occurred_at: chrono::NaiveDateTime,
    pub detail: Option<String>,
}

/// `customerDocumentScope(userId)` as SQL over the document alias `alias`:
/// the customer's directly owned documents and their personal tenant's.
/// `param` is the placeholder bound to the customer's user id (`$2`).
pub fn customer_document_scope(alias: &str, param: &str) -> String {
    format!(
        r#"({alias}."ownerUserId" = {param} OR EXISTS (SELECT 1 FROM "Organisation" scope_o WHERE scope_o.id = {alias}."organisationId" AND scope_o."personalOwnerUserId" = {param}))"#
    )
}
