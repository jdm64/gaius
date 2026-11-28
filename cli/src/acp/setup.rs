/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    acp::engine::ACPEngine,
    actor::{HarnessActorClient, HarnessEvent, HarnessRxHandle},
    config::Config,
    harness::Harness,
    models::{ModelDef, Models},
    skills::SkillIndex,
};
use agent_client_protocol::Error;
use core::error::Error as CoreError;
use tokio::sync::mpsc::UnboundedReceiver;

pub struct EngineSetup {
    pub engine: ACPEngine,
    pub events: UnboundedReceiver<HarnessEvent>,
}

impl EngineSetup {
    pub async fn models(config: &Config) -> Result<Vec<ModelDef>, Error> {
        Models::list(config)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))
    }

    pub fn model(models: &[ModelDef], config: &Config) -> Option<ModelDef> {
        Models::first_from_recent(models).or_else(|| Models::first_from_config(config, models).ok())
    }

    async fn actor_internal(
        model: &Option<ModelDef>,
        config: &Config,
    ) -> Result<(HarnessActorClient, HarnessRxHandle), Box<dyn CoreError>> {
        let mut harness = Harness::new(config, None)?;
        if let Some(model) = model {
            harness.set_model(model.clone()).await?;
        }
        Ok(HarnessActorClient::new(harness)?)
    }

    pub async fn actor(
        model: &Option<ModelDef>,
        config: &Config,
    ) -> Result<(HarnessActorClient, HarnessRxHandle), Error> {
        Self::actor_internal(model, config)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))
    }

    pub fn skills() -> Result<SkillIndex, Error> {
        SkillIndex::load().map_err(|err| Error::internal_error().data(err.to_string()))
    }
}
