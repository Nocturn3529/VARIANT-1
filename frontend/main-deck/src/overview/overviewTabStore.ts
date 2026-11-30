import {createExternalStore} from "../state/createModuleStore";

export type OverviewTab = "python" | "inference" | "system" | "cloud" | "models";

const store = createExternalStore<{tab: OverviewTab}>({tab: "python"});

export function selectOverviewTab(tab: OverviewTab): void {
  if (store.getState().tab !== tab) store.setState({tab});
}

export function useOverviewTab(): OverviewTab {
  return store.useStore().tab;
}
