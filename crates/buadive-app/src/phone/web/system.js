// Which kind of computer Dive runs on. The page it serves says so before anything else can, and so does every state.
export let windows, device;
export function runsOn(system) { windows = system === 'windows'; device = windows ? 'PC' : 'Mac'; }
runsOn(document.documentElement.dataset.system);
