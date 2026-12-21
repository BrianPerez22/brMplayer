use brm_core::now_ms;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub fn generate_room_code() -> String {
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

pub fn normalize_code(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.len() == 8 {
        Some(clean)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomMember {
    pub id: String,
    pub name: String,
    pub host: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RoomPlaybackState {
    pub track_id: Option<String>,
    pub position_sec: f64,
    pub playing: bool,
    pub start_at_ms: i64,
    pub queue: Vec<String>,
    pub look: Option<serde_json::Value>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRoomMsg {
    Create { name: String },
    Join { code: String, name: String },
    Leave,
    Ping { t: i64 },
    State { state: RoomPlaybackState },
    Cmd { action: String, payload: Option<serde_json::Value> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerRoomMsg {
    RoomJoined {
        code: String,
        member_id: String,
        role: String,
        members: Vec<RoomMember>,
        state: RoomPlaybackState,
    },
    Members { members: Vec<RoomMember> },
    State { state: RoomPlaybackState },
    Cmd { from: String, action: String, payload: Option<serde_json::Value> },
    Pong { t: i64, server_ms: i64 },
    Closed { reason: String },
    Error { message: String },
}

struct Room {
    host_id: String,
    members: HashMap<String, RoomMember>,
    state: RoomPlaybackState,
    tx: broadcast::Sender<ServerRoomMsg>,
}

#[derive(Clone, Default)]
pub struct RoomHub {
    rooms: Arc<RwLock<HashMap<String, Room>>>,
}

impl RoomHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn create_room(
        &self,
        host_name: String,
    ) -> (String, String, broadcast::Receiver<ServerRoomMsg>, ServerRoomMsg) {
        let mut rooms = self.rooms.write().await;
        let mut code = generate_room_code();
        while rooms.contains_key(&code) {
            code = generate_room_code();
        }
        let member_id = Uuid::new_v4().to_string();
        let member = RoomMember {
            id: member_id.clone(),
            name: sanitize_name(&host_name),
            host: true,
        };
        let mut members = HashMap::new();
        members.insert(member_id.clone(), member.clone());
        let (tx, rx) = broadcast::channel(64);
        let state = RoomPlaybackState {
            updated_at_ms: now_ms(),
            ..Default::default()
        };
        rooms.insert(
            code.clone(),
            Room {
                host_id: member_id.clone(),
                members,
                state: state.clone(),
                tx,
            },
        );
        let joined = ServerRoomMsg::RoomJoined {
            code: code.clone(),
            member_id: member_id.clone(),
            role: "host".into(),
            members: vec![member],
            state,
        };
        (code, member_id, rx, joined)
    }

    pub async fn join_room(
        &self,
        raw_code: &str,
        name: String,
    ) -> Result<(String, String, broadcast::Receiver<ServerRoomMsg>, ServerRoomMsg), String> {
        let code = normalize_code(raw_code).ok_or_else(|| "Código de sala inválido.".to_string())?;
        let mut rooms = self.rooms.write().await;
        let room = rooms
            .get_mut(&code)
            .ok_or_else(|| "Sala no encontrada o cerrada.".to_string())?;
        let member_id = Uuid::new_v4().to_string();
        let member = RoomMember {
            id: member_id.clone(),
            name: sanitize_name(&name),
            host: false,
        };
        room.members.insert(member_id.clone(), member);
        let list: Vec<RoomMember> = room.members.values().cloned().collect();
        let _ = room.tx.send(ServerRoomMsg::Members {
            members: list.clone(),
        });
        let rx = room.tx.subscribe();
        let joined = ServerRoomMsg::RoomJoined {
            code: code.clone(),
            member_id: member_id.clone(),
            role: "guest".into(),
            members: list,
            state: room.state.clone(),
        };
        Ok((code, member_id, rx, joined))
    }

    pub async fn update_state(&self, code: &str, member_id: &str, mut state: RoomPlaybackState) {
        let mut rooms = self.rooms.write().await;
        let Some(room) = rooms.get_mut(code) else { return };
        if room.host_id != member_id {
            return;
        }
        state.updated_at_ms = now_ms();
        room.state = state.clone();
        let _ = room.tx.send(ServerRoomMsg::State { state });
    }

    pub async fn relay_cmd(
        &self,
        code: &str,
        member_id: &str,
        action: String,
        payload: Option<serde_json::Value>,
    ) {
        let rooms = self.rooms.read().await;
        if let Some(room) = rooms.get(code) {
            let _ = room.tx.send(ServerRoomMsg::Cmd {
                from: member_id.to_string(),
                action,
                payload,
            });
        }
    }

    pub async fn leave_room(&self, code: &str, member_id: &str) {
        let mut rooms = self.rooms.write().await;
        let Some(room) = rooms.get_mut(code) else { return };
        if room.host_id == member_id {
            let _ = room.tx.send(ServerRoomMsg::Closed {
                reason: "El anfitrión salió de la sala.".into(),
            });
            rooms.remove(code);
        } else {
            room.members.remove(member_id);
            let list: Vec<RoomMember> = room.members.values().cloned().collect();
            let _ = room.tx.send(ServerRoomMsg::Members { members: list });
        }
    }

    pub async fn active_rooms(&self) -> usize {
        self.rooms.read().await.len()
    }
}

fn sanitize_name(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    if s.is_empty() {
        "Oyente".into()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn room_lifecycle_host_and_guest() {
        let hub = RoomHub::new();
        let (code, host_id, mut host_rx, _) = hub.create_room("Brian".into()).await;
        let (_c2, guest_id, mut guest_rx, joined) = hub.join_room(&code, "Invitado".into()).await.unwrap();
        assert!(matches!(joined, ServerRoomMsg::RoomJoined { role, .. } if role == "guest"));
        assert!(matches!(host_rx.recv().await.unwrap(), ServerRoomMsg::Members { members } if members.len() == 2));

        hub.update_state(
            &code,
            &host_id,
            RoomPlaybackState {
                track_id: Some("abc".into()),
                playing: true,
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerRoomMsg::State { .. }));

        hub.leave_room(&code, &guest_id).await;
        hub.leave_room(&code, &host_id).await;
        assert_eq!(hub.active_rooms().await, 0);
    }
}
