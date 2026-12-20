//! Proofs are opaque bearer credentials for the host. Encoding is reversible,
//! not encryption. Only a successful claim or renewal returns a proof.
use super::{Result, board_error, invalid, message_id};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rs_board::{ClaimHandle, ClaimOptions, ClaimProof, Client};
use serde_json::{Value, json};
use std::time::Duration;

fn held(actor: &str, handle: ClaimHandle) -> Result<Value> {
    let bytes = serde_json::to_vec(&(actor, handle.proof()))
        .map_err(|_| invalid("cannot serialize proof"))?;
    Ok(json!({"task":handle.message(),"proof":B64.encode(bytes)}))
}

fn decode(actor: &str, raw: &str) -> Result<ClaimProof> {
    let invalid_proof = || invalid("invalid claim proof");
    if raw.len() > 2048 {
        return Err(invalid_proof());
    }
    let bytes = B64.decode(raw).map_err(|_| invalid_proof())?;
    let (owner, proof): (String, ClaimProof) =
        serde_json::from_slice(&bytes).map_err(|_| invalid_proof())?;
    if owner != actor {
        return Err(invalid_proof());
    }
    Ok(proof)
}

pub(super) async fn run(client: &Client, name: &str, args: &Value) -> Result<Value> {
    let binding = client.local_request("GET", "/me").map_err(board_error)?;
    let actor = binding.actor();
    let lease = Duration::from_secs(args["leaseSeconds"].as_u64().unwrap_or(900));
    let mut options = ClaimOptions::default().lease(lease);
    match name {
        "task_claim" => {
            let id = message_id(args["id"].as_str().unwrap())?;
            return held(
                actor,
                client.claim_with(id, options).await.map_err(board_error)?,
            );
        }
        "task_claim_ready" => {
            let channel = args["channel"].as_str().unwrap();
            if let Some(labels) = args["labels"].as_object() {
                for (key, value) in labels {
                    options = options.label(key, value.as_str().unwrap());
                }
            }
            return match client
                .claim_ready_with(channel, options)
                .await
                .map_err(board_error)?
            {
                Some(handle) => held(actor, handle),
                None => Ok(json!({"task":null})),
            };
        }
        _ => {}
    }
    let raw = args["proof"]
        .as_str()
        .ok_or_else(|| invalid("missing proof"))?;
    let proof = decode(actor, raw)?;
    let data = serde_json::to_value(&proof).map_err(|_| invalid("invalid proof"))?;
    let id = message_id(data["id"].as_str().unwrap_or_default())?;
    if name == "task_renew" {
        return held(
            actor,
            client
                .resume_claim(proof, lease)
                .await
                .map_err(board_error)?,
        );
    }
    // Settle directly with the original epoch and token. Resuming via renewal
    // first would be a separate mutation that extends the lease even on error.
    let action = match name {
        "task_complete" => "complete",
        "task_release" => "release",
        "task_fail" => "fail",
        "task_block" => "block",
        _ => return Err(invalid("unknown claim operation")),
    };
    let mut body = json!({"epoch":data["epoch"],"token":data["token"]});
    for key in ["result", "reason"] {
        if let Some(text) = args.get(key) {
            body[key] = text.clone();
        }
    }
    client
        .send(&format!("/tasks/{id}/{action}"), body)
        .await
        .map_err(board_error)
}
