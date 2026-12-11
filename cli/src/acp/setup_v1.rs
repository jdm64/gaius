/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    acp::{
        engine::{ACPEngine, SharedEngine},
        event::ACPEventHandler,
        protocol_v1::ProtocolV1,
        setup::EngineSetup,
    },
    config::Config,
};
use agent_client_protocol::{
    Agent, Client, ConnectTo, ConnectionTo, Dispatch, Error, HandleDispatchFrom, Handled,
    v1::schema::{ClientNotification, ClientRequest},
};
use core::fmt::Debug;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct ACPSetupV1 {
    config: Arc<Config>,
}

impl ACPSetupV1 {
    pub fn new(config: Arc<Config>) -> Self {
        Self { config }
    }
}

impl ConnectTo<Client> for ACPSetupV1 {
    async fn connect_to(self, client: impl ConnectTo<Agent>) -> Result<(), Error> {
        let EngineSetup { engine, events } =
            ACPEngine::setup(self.config, Box::new(ProtocolV1)).await?;
        let actor_tx = engine.actor.clone_tx();
        let session_id = engine.sess_state.clone_active();
        let prompts = engine.prompts.clone();
        let engine: SharedEngine = Arc::new(Mutex::new(engine));

        Agent
            .v1()
            .name("gaius")
            .with_handler(ACPDispatchV1::new(engine.clone()))
            .connect_with(client, async move |cx| {
                let handler = ACPEventHandler::new(
                    events,
                    actor_tx,
                    session_id,
                    prompts,
                    Box::new(ProtocolV1),
                    engine,
                );
                handler.run(cx.into()).await;
                Ok(())
            })
            .await
    }
}

pub struct ACPDispatchV1 {
    engine: SharedEngine,
}

impl ACPDispatchV1 {
    pub fn new(engine: SharedEngine) -> Self {
        Self { engine }
    }
}

impl HandleDispatchFrom<Client> for ACPDispatchV1 {
    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        cx: ConnectionTo<Client>,
    ) -> Result<Handled<Dispatch>, Error> {
        let message = match message.into_request::<ClientRequest>()? {
            Ok((req, responder)) => {
                self.engine
                    .lock()
                    .await
                    .handle_request(req.into(), responder, cx)
                    .await?;
                return Ok(Handled::Yes);
            }
            Err(message) => message,
        };

        let message = match message.into_notification::<ClientNotification>()? {
            Ok(notif) => {
                self.engine
                    .lock()
                    .await
                    .handle_notification(notif.into(), cx)
                    .await;
                return Ok(Handled::Yes);
            }
            Err(message) => message,
        };

        Ok(Handled::No {
            message,
            retry: false,
        })
    }

    fn describe_chain(&self) -> impl Debug {
        "Gaius (ACP v1)"
    }
}
