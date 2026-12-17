import { Button, Field } from '@aeon-ui/react'
import { useState } from "react";
import { useAsyncAction } from "../hooks/useAsyncAction";
import { recoverAnyFromTx, type RecoverAnyFromTxResult } from "../wallet/recoverFromTx";
import { playWalletSound } from "../wallet/soundService";
import { toastError, toastSuccess } from "../wallet/toast";
import { AsyncActionPrompt } from "./AsyncActionPrompt";

function count(n: number, noun: string): string {
  return `${n} ${noun}${n === 1 ? "" : "s"}`;
}

function summary(r: RecoverAnyFromTxResult): { title: string; body?: string } {
  const found: string[] = [];
  if (r.brc29) found.push(`${count(r.brc29, "same-vault payment")}`);
  if (r.funding) found.push(`${count(r.funding, "BSV output")} (+${r.fundingSats.toLocaleString()} sats)`);
  if (r.items) found.push(`${count(r.items, "item")}`);
  if (found.length > 0) return { title: `Recovered ${found.join(" · ")}` };
  if (r.ours === 0) {
    return {
      title: "Nothing here for this wallet",
      body: "No output matches this account's receive addresses or local sibling notices. If this was a peer BRC-29 payment, ask the sender to resend the payment notice (a txid alone cannot derive a BRC-29 key).",
    };
  }
  if (r.spent === r.ours) {
    return {
      title: "Already spent",
      body: "Everything this transaction paid this wallet has been spent since.",
    };
  }
  return {
    title: "Nothing new to recover",
    body: r.unrecognized
      ? `${count(r.unrecognized, "output")} could not be named as an item yet. Try again in a minute.`
      : "This wallet already holds what this transaction paid it.",
  };
}

/**
 * Recover from transaction: the sender's txid brings back item tips a
 * reinstall cannot rediscover from keys alone.
 */
export function RecoverFromTxPanel() {
  const action = useAsyncAction<"recover">();
  const [txid, setTxid] = useState("");
  const ready = /^[0-9a-f]{64}$/i.test(txid.trim());

  const recover = async () => {
    const done: { result?: RecoverAnyFromTxResult } = {};
    const outcome = await action.run("recover", async () => {
      done.result = await recoverAnyFromTx(txid);
    });
    if (!outcome.ok) {
      if (outcome.error) {
        playWalletSound("error");
        toastError("Recover failed", outcome.error);
      }
      return;
    }
    if (!done.result) return;
    const { title, body } = summary(done.result);
    playWalletSound("soft");
    toastSuccess(title, body);
    if (done.result.items || done.result.funding || done.result.brc29) setTxid("");
  };

  return (
    <div
      className="nav-section-body settings-detail settings-scroll"
      data-aeon-scope="recover-from-tx"
      data-aeon-state={action.stateAttr}
    >
      <form
        className="settings-form settings-form-compact"
        data-aeon-part="form"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready && !action.busy) void recover();
        }}
      >
        <div className="confirm-password-copy">
          <p className="confirm-password-lede">
            Scans a transaction for BSV payments to your receive addresses,
            1Sat items, and same-vault BRC-29 transfers. For external peer
            BRC-29 payments, ask the sender to resend the payment notice.
          </p>
        </div>
        <Field.Root className="field">
          <Field.Label htmlFor="recover-txid">Transaction id</Field.Label>
          <Field.Control
            id="recover-txid"
            className="mono"
            value={txid}
            disabled={action.busy}
            onChange={(e) => setTxid(e.target.value.trim())}
            placeholder="64 hex characters"
            autoComplete="off"
            spellCheck={false}
            autoFocus
          />
        </Field.Root>
        <div className="actions">
          <Button.Root variant="solid"
            type="submit"
            className="btn btn-primary"
            data-aeon-part="trigger"
            disabled={!ready || action.busy}
          >
            <Button.Label>{action.running("recover") ? "Recovering…" : "Recover"}</Button.Label>
          </Button.Root>
        </div>
      </form>
      <AsyncActionPrompt action={action} />
    </div>
  );
}
