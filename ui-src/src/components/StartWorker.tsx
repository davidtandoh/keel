// "Start a worker" for people: pick an agent, a folder and a task, then review
// the guarded job.dispatch plan. Nothing starts before Confirm.
import { useId, useRef, useState } from "react";
import { useResource } from "../api";
import { SOURCES, useConsole, type Console } from "../console/store";
import type { Api } from "../console/model";
import { shellWord } from "../format";
import { serverMode } from "../model";
import { harnessName } from "../vocab";
import { BrandMark } from "./BrandMark";
import { Banner, Tags } from "./kit";
import { RunAction } from "./RunAction";

// The agents the job.dispatch schema accepts.
const AGENTS = ["codex", "claude"];
const MAX_PROMPT = 4000;
const SAMPLE_FOLDER = "/path/to/your/project";

const INTERACTIVE_LABEL = "Start an interactive session instead";

// The job.dispatch preview describes a detached job. It is not a shell command.
function interactiveCommand(agent: string, cwd: string) {
  if (!cwd) return agent;
  if (cwd.startsWith("/")) return `cd ${shellWord(cwd)} && ${agent}`;
}

function StartWorkerForm({ c }: { c: Console }) {
  const id = useId();
  const [agent, setAgent] = useState(AGENTS[0]);
  const [path, setPath] = useState("");
  const cwd = path.trim();
  const [missing, setMissing] = useState("");
  const folder = useRef<HTMLInputElement>(null);
  const prompt = useRef<HTMLTextAreaElement>(null);
  // Projects only suggest folders, so a failed load leaves the field usable.
  const loaded = useResource(SOURCES.projects, 0, false);
  const projects: Api[] = Array.isArray(loaded.data.projects)
    ? loaded.data.projects
    : [];
  const mode = serverMode(c.e.session);

  function review() {
    const text = prompt.current?.value.trim() ?? "";
    if (!cwd.startsWith("/")) {
      setMissing("Enter the full folder path, starting with /.");
      folder.current?.focus();
    } else if (!text) {
      setMissing("Describe the task first.");
      prompt.current?.focus();
    } else c.plan("job.dispatch", { agent, cwd, prompt: text });
  }

  return (
    <div className="start-worker">
      {mode.interactive === false && (
        <Banner tone="warn" title="Read-only console">
          Open Studio on this machine's loopback address to start a worker here.
        </Banner>
      )}
      <div role="group" aria-labelledby={`${id}-agent`}>
        <span id={`${id}-agent`} className="start-label">
          Agent
        </span>
        <Tags>
          {AGENTS.map((name) => (
            <button
              key={name}
              type="button"
              aria-pressed={agent === name}
              onClick={() => setAgent(name)}
            >
              <BrandMark id={name} />
              {harnessName(name)}
            </button>
          ))}
        </Tags>
      </div>
      <label>
        <span className="start-label">Folder</span>
        <input
          ref={folder}
          type="text"
          value={path}
          onChange={(event) => setPath(event.target.value)}
          list={`${id}-folders`}
          placeholder={SAMPLE_FOLDER}
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      <datalist id={`${id}-folders`}>
        {projects.map((project) => (
          <option key={project.path} value={project.path}>
            {project.name}
          </option>
        ))}
      </datalist>
      <label>
        <span className="start-label">Task</span>
        <textarea
          ref={prompt}
          rows={5}
          maxLength={MAX_PROMPT}
          placeholder="What should the agent do?"
        />
      </label>
      {missing && (
        <p className="hint bad" role="alert">
          {missing}
        </p>
      )}
      <RunAction
        label="Review plan"
        icon="preview"
        onOpen={review}
        commandLabel={INTERACTIVE_LABEL}
        command={interactiveCommand(agent, cwd)}
      />
      <p className="hint">You confirm the plan before anything starts.</p>
    </div>
  );
}

export function StartWorker() {
  const c = useConsole();
  return (
    <RunAction
      label="Start a worker"
      icon="start"
      commandLabel={INTERACTIVE_LABEL}
      command={AGENTS[0]}
      onOpen={() =>
        c.open("Workers", "Start a worker", (current) => (
          <StartWorkerForm c={current} />
        ))
      }
    />
  );
}
