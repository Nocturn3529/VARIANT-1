import {createExternalStore} from "./createModuleStore";

// Only the main Deck can make this available after the initial profile checks.
const setup = createExternalStore({canResume: false, open: false});
export const useModelSetup = setup.useStore;
export const setModelSetup = setup.setState;

export function openModelSetup() {
  if (setup.getState().canResume) setup.setState({open: true});
}

export function pauseModelSetup() {
  setup.setState({open: false});
}
