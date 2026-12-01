const { invoke } = window.__TAURI__.core;
const container = document.getElementById('controls');
const settings = document.getElementById('settings');
const toggle = document.getElementById('settings-toggle');
const status = document.getElementById('status');
const quality = document.getElementById('quality');
const fit = document.getElementById('fit');
const apply = document.getElementById('apply');
let expanded = false;
async function setExpanded(next) {
  if (!next) { settings.hidden = true; container.classList.remove('open'); }
  try {
    await invoke('resize_mirror_controls', { expanded: next });
    expanded = next; toggle.setAttribute('aria-expanded', String(next));
    if (next) { settings.hidden = false; container.classList.add('open'); }
  } catch (error) { status.textContent = String(error); }
}
toggle.addEventListener('click', () => setExpanded(!expanded));
document.addEventListener('keydown', (event) => {
  if (event.altKey && !event.ctrlKey && !event.metaKey && event.key.toLowerCase() === 'q') {
    event.preventDefault();
    if (!event.repeat) document.querySelector('[data-action="stop"]').click();
  } else if (event.key === 'Escape' && expanded) {
    setExpanded(false);
    toggle.focus();
  }
});
document.querySelectorAll('[data-action]').forEach((button) => button.addEventListener('click', async () => {
  button.disabled = true;
  try {
    const action = button.dataset.action;
    const result = await invoke(action === 'stop' ? 'stop_mirror' : 'mirror_control', action === 'stop' ? {} : { action });
    if (action === 'screenshot') { button.textContent = 'Screenshot saved'; button.title = result; }
    status.textContent = action === 'play-pause' ? 'Playback command sent.' : '';
  } catch (error) { if (!expanded) await setExpanded(true); status.textContent = String(error); }
  finally { button.disabled = false; }
}));
invoke('mirror_options').then((value) => {
  quality.value = value.quality;
  fit.value = value.fit_mode || (value.actual_size ? 'actual' : 'fit');
  if (value.virtual_app) {
    document.querySelector('.settings-header strong').textContent = 'Virtual display';
    document.querySelector('.crop-note').hidden = true;
    for (const option of fit.options) {
      if (option.value === 'fit') option.textContent = 'Fit display';
      if (option.value === 'zoom_16_9' || option.value === 'fill') option.hidden = true;
    }
    for (const action of ['back', 'home', 'recent', 'screenshot', 'play-pause']) {
      document.querySelector(`[data-action="${action}"]`).hidden = true;
    }
    document.querySelector('.separator').hidden = true;
  }
}).catch((error) => { status.textContent = String(error); });
apply.addEventListener('click', async () => {
  apply.disabled = true; apply.textContent = 'Restarting…';
  try { await invoke('update_mirror_view', { quality: quality.value, fitMode: fit.value }); }
  catch (error) { status.textContent = String(error); apply.textContent = 'Try again'; apply.disabled = false; }
});

const sendFiles = document.getElementById('send-files');
sendFiles.addEventListener('click', async () => {
  sendFiles.disabled = true;
  status.textContent = 'Sending files…';
  try {
    const result = await invoke('share_with_mirror');
    status.textContent = !result ? '' : result.sent
      ? `Sent ${result.sent} of ${result.total} files to ${result.folder}.`
      : 'No files were sent. Check the connection and try again.';
    status.title = result?.errors.join('\n') ?? '';
  } catch (error) {
    status.textContent = `Couldn’t send files. ${String(error)}`;
  } finally {
    sendFiles.disabled = false;
  }
});
