import {useRef, useState, type FormEvent} from "react";
import type {GeminiProjectSignIn} from "./store";
import {Button} from "./ui/Button";
import {Overlay} from "./ui/Overlay";

export function GeminiProjectDialog({projectId, hasClient, onConnect, onClose}: {
  projectId: string; hasClient: boolean; onConnect: (settings: GeminiProjectSignIn) => void; onClose: () => void;
}) {
  const [project, setProject] = useState(projectId);
  const [error, setError] = useState("");
  const pending = useRef(false);
  const fileInput = useRef<HTMLInputElement>(null);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (pending.current) return;
    pending.current = true;
    const form = event.currentTarget;
    try {
      const settings: GeminiProjectSignIn = {project_id: project.trim()};
      if (!hasClient) {
        const file = fileInput.current?.files?.[0];
        if (!file || file.size > 32768) throw new Error();
        const client = JSON.parse(await file.text())?.installed;
        if (typeof client?.client_id !== "string" || !client.client_id || typeof client.client_secret !== "string" || !client.client_secret) throw new Error();
        settings.desktop_client = {client_id: client.client_id, client_secret: client.client_secret};
      }
      if (form.isConnected) onConnect(settings);
    } catch {
      if (form.isConnected) setError("Choose the JSON file downloaded for a Desktop app OAuth client in Google Cloud.");
    } finally {
      pending.current = false;
    }
  }

  return <Overlay className="provider-oauth-overlay" labelledBy="gemini-project-title" onClose={onClose}>
    <form className="provider-oauth-dialog" onSubmit={submit}>
      <h3 id="gemini-project-title">Connect a Gemini API project</h3>
      <p>Google applies Gemini API quota and any charges to this project. Enable the Generative Language API on it. Google will ask for the Cloud Platform permission when you sign in.</p>
      <label className="provider-pool-label">Google Cloud project ID
        <input required pattern="[a-z][a-z0-9\-]{4,28}[a-z0-9]" value={project}
          onChange={event => setProject(event.target.value)} autoComplete="off" spellCheck={false}/>
      </label>
      {!hasClient && <label className="provider-pool-label">Desktop OAuth client JSON
        <input ref={fileInput} type="file" accept=".json,application/json" required onChange={() => setError("")}/>
      </label>}
      {error && <p role="alert">{error}</p>}
      <a href="https://ai.google.dev/gemini-api/docs/oauth" target="_blank" rel="noreferrer">Google project and OAuth setup ↗</a>
      <footer className="provider-oauth-dialog__footer">
        <Button type="button" tone="quiet" onClick={onClose}>Cancel</Button>
        <Button type="submit" tone="primary">Continue to Google</Button>
      </footer>
    </form>
  </Overlay>;
}
