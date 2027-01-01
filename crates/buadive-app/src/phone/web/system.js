// Which kind of computer is on show. The page says so for the one it comes from before anything else can, and every state does for its own.
export let windows, device;
export const served = document.documentElement.dataset.system;
export function runsOn(system) { windows = system === 'windows'; device = windows ? 'PC' : 'Mac'; }
runsOn(served);
