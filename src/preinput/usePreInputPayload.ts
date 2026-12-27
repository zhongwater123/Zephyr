import { listen } from "@tauri-apps/api/event";
import { useLayoutEffect, useState } from "preact/hooks";
import type { PreInputPayload } from "../domain";
import { preinputApi } from "../ipc/client";

const initialPayload: PreInputPayload = {
  sessionId: 0,
  text: "",
  state: "recording",
  confirmedChars: 0,
  message: "正在聆听",
  seq: 0,
};

export function usePreInputPayload() {
  const [payload, setPayload] = useState<PreInputPayload | null>(null);

  useLayoutEffect(() => {
    document.documentElement.classList.add("preinput-root");
    document.body.classList.add("preinput-body");
    let disposed = false;
    let latestSession = 0;
    let latestSeq = 0;
    let closed = false;

    const receive = (next: PreInputPayload, hide = false) => {
      if (disposed || next.sessionId < latestSession) return;
      if (next.sessionId === latestSession && (closed || next.seq <= latestSeq)) return;
      latestSession = next.sessionId;
      latestSeq = next.seq;
      closed = hide;
      setPayload(hide ? null : next);
    };

    // Subscribe before reading the snapshot. Events can race either the
    // subscriptions or the reply, including a new session after an empty read.
    const listeners = [
      listen<PreInputPayload>("preinput_show", ({ payload }) => receive(payload)),
      listen<PreInputPayload>("preinput_update", ({ payload }) => receive(payload)),
      listen<PreInputPayload>("preinput_hide", ({ payload }) => receive(payload, true)),
    ];
    const ready = Promise.allSettled(listeners);
    void ready.then(async (results) => {
      if (disposed) return;
      if (results.some((result) => result.status === "rejected")) {
        console.warn("Preinput event subscription failed");
      }
      const session = latestSession;
      const seq = latestSeq;
      try {
        const snapshot = await preinputApi.getPayload();
        if (disposed) return;
        if (snapshot) receive(snapshot);
        else if (session === latestSession && seq === latestSeq) {
          closed = true;
          setPayload(null);
        }
      } catch {
        // Already registered event listeners still supply live updates.
      }
    });

    return () => {
      disposed = true;
      document.documentElement.classList.remove("preinput-root");
      document.body.classList.remove("preinput-body");
      void ready.then((results) => {
        for (const result of results) {
          if (result.status === "fulfilled") result.value();
        }
      });
    };
  }, []);

  return { payload: payload ?? initialPayload, visible: payload !== null };
}
