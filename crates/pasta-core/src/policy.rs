use crate::{AllowedAction, ManifestInspection, PastaError, ProtectionStatus};

/// Central admission gate. UI and service adapters must use this policy rather
/// than making their own decision about job eligibility.
pub fn allowed_actions(inspection: &ManifestInspection) -> Vec<AllowedAction> {
    let mut actions = vec![AllowedAction::InspectMetadata, AllowedAction::SelectTracks];
    if inspection.protection == ProtectionStatus::Clear {
        actions.push(AllowedAction::CreateClearMediaJob);
    }
    actions
}

pub fn require_clear_media(inspection: &ManifestInspection) -> Result<(), PastaError> {
    if inspection.protection == ProtectionStatus::Clear {
        Ok(())
    } else {
        Err(PastaError::ProtectedPlaybackBoundary)
    }
}
