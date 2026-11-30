//! A one-use, credential-disabled environment for a blank builder. Its frozen
//! v1 pin survives deletion. Removing the environment before warm-up prevents
//! environment upgrades or ordinary reattachment to the original pin.
use crate::{
    error::AppError,
    output::Output,
    provider::{Environment, Provider, Sandbox},
    state::{Member, Role},
    system,
};

pub const LABEL: &str = "boatparty.builder-environment";

pub struct TemporaryEnvironment<'a> {
    provider: &'a dyn Provider,
    out: Output,
    pub env: Environment,
}

impl<'a> TemporaryEnvironment<'a> {
    pub fn create(provider: &'a dyn Provider, out: Output) -> Result<Self, AppError> {
        let name = format!("bp-builder-{}", system::uuid_v4()?);
        let env = provider.create_builder_environment(&name)?;
        let temp = Self { provider, out, env };
        if !temp.env.isolated_at_creation {
            return Err(AppError::new(
                "base_build_failed",
                "provider did not confirm a new environment with every credential type disabled",
            ));
        }
        Ok(temp)
    }
}

impl Drop for TemporaryEnvironment<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.provider.delete_environment(&self.env.id) {
            self.out.note(format_args!("could not remove temporary environment {}: {e}. Remove it with boat env rm before building again.", self.env.name));
        }
    }
}

/// Accept only a locally witnessed request for this exact sandbox. Labels or
/// a safe-looking name alone cannot establish the origin of an adopted disk.
pub fn builder_environment(member: &Member) -> Option<&str> {
    if member.role != Role::Builder
        || member.id.as_deref()? != member.extra.get("isolated_created_id")?.as_str()?
    {
        return None;
    }
    member.extra.get("builder_environment")?.as_str()
}

pub fn matches(member: &Member, sandbox: &Sandbox) -> bool {
    builder_environment(member).is_some_and(|name| {
        member.id.as_deref() == Some(&sandbox.id)
            && sandbox.labels.get(LABEL).map(String::as_str) == Some(name)
            && sandbox.environment.name.as_deref() == Some(name)
            && sandbox.environment.version == Some(1)
    })
}

/// Fail closed if the original environment still exists or its name was reused.
pub fn verify(member: &Member, sandbox: &Sandbox, provider: &dyn Provider) -> Result<(), AppError> {
    if !matches(member, sandbox)
        || member
            .extra
            .get("had_environment")
            .is_some_and(|v| v == true)
        || provider
            .environments()?
            .iter()
            .any(|e| Some(e.name.as_str()) == builder_environment(member))
    {
        return Err(AppError::new(
            "base_build_failed",
            "builder lacks a verified isolated v1 pin on a retired environment",
        )
        .with_hint("preserve needed files, run boatparty base rm and rebuild on a fresh builder"));
    }
    Ok(())
}
