import {useChatProjects} from "../state/chatProjectStore";
import {useSessionState} from "../state/sessionStore";

export function usePaneChatOwner(id: string) {
  const {items} = useSessionState();
  const session = items.find(item => item.id === id);
  const {projects} = useChatProjects();
  const project = projects[id] !== undefined ? projects[id] : session?.project;
  const name = session?.title || id;
  const duplicate = items.some(item => item.id !== id && item.title === name);
  const title = duplicate ? `${name} · ${id.slice(-6).replace(/^[-_:]/,"")}` : name;
  const label = project ? `${title} · ${project.name}` : title;
  return {title, label, project: project?.name, root: project?.root};
}
