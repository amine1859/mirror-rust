const { invoke } = window.__TAURI__.core;
const { getCurrentWindow } = window.__TAURI__.window;
const currentWindow = getCurrentWindow();
const el = (id) => document.getElementById(id);
const state = { devices: [], selected: null, active: false, starting: false, reconnecting: false, minimizedForMirror: false, settings: null };
const defaults = { ip: '', connect_port: '5555', pair_port: '5555', quality: 'Medium', theme: 'dark', accent: 'pink', auto_connect: false, last_device: '', resume_mirroring: true };
function show(name) { document.querySelectorAll('.screen').forEach((view) => { view.hidden = view.id !== name; }); document.querySelector('.app').scrollTop = 0; }
function message(text, error = false) { el('message').textContent = text; el('message').classList.toggle('error', error); }
function log(text) {
  const activity = el('activity');
  const line = `[${new Date().toLocaleTimeString()}] ${text}\n`;
  activity.textContent = (activity.textContent + line).slice(-24000);
}
async function call(command, args = {}) { try { return await invoke(command, args); } catch (error) { throw new Error(typeof error === 'string' ? error : (error?.message || String(error))); } }
async function save() { if (state.settings) { try { await call('save_settings', { settings: state.settings }); } catch (error) { log(`Could not save settings: ${error.message}`); } } }
function render() {
  const device = state.selected;
  const ready = !!device && (device.source === 'mdns' || device.state === 'device');
  el('device-card').hidden = !device;
  el('device-name').textContent = device?.model || device?.serial || 'Phone';
  el('device-status').textContent = device ? (device.state === 'unauthorized' ? 'Unlock your phone and allow USB debugging' : device.state === 'offline' ? 'Phone is offline' : device.source === 'mdns' ? 'Available over Wi-Fi' : 'Ready to mirror') : '';
  el('status-dot').dataset.state = ready ? 'ready' : 'error';
  el('choose-device').hidden = state.devices.length < 2;
  el('start').disabled = !ready || state.active || state.starting;
  el('watch').disabled = !ready || state.active || state.starting;
  el('start').hidden = state.active;
  el('watch').hidden = state.active;
  el('unlock-from-pc').hidden = !ready || state.active;
  el('unlock-from-pc').disabled = state.starting;
  el('stop').hidden = !state.active && !state.reconnecting;
  el('stop').textContent = state.reconnecting ? 'Cancel reconnect' : 'Stop Mirroring';
  el('send-files').hidden = state.active || device?.source !== 'adb' || !ready;
}
async function selectDevice(device, persist = true) {
  state.selected = device;
  if (device && persist && state.settings) { state.settings.last_device = device.serial; await save(); }
  render();
}
async function discover({ silent = false } = {}) {
  if (!silent) message('Looking for your phone…');
  el('refresh').disabled = true;
  try {
    const devices = await call('discover_devices');
    state.devices = devices;
    const remembered = devices.find((device) => device.serial === state.settings?.last_device && device.state === 'device');
    const current = devices.find((device) => device.serial === state.selected?.serial && device.state === 'device');
    const chosen = remembered || current || devices.find((device) => device.source === 'adb' && device.state === 'device') || devices.find((device) => device.state === 'device') || devices[0] || null;
    await selectDevice(chosen, false);
    renderDeviceList();
    if (!state.active) message(chosen ? (chosen.state === 'unauthorized' ? 'Approve the USB debugging request on your phone.' : chosen.state === 'offline' ? 'Reconnect your phone and try again.' : 'Your phone is ready.') : 'No phone found. Connect by USB or set up Wi-Fi.');
    log(`${devices.length} device(s) found`);
    return !!chosen;
  } catch (error) { message(`Couldn’t find devices: ${error.message}`, true); log(error.message); return false; }
  finally { el('refresh').disabled = false; }
}
function renderDeviceList() {
  const list = el('device-list'); list.replaceChildren();
  if (!state.devices.length) { const empty = document.createElement('p'); empty.className = 'small'; empty.textContent = 'No phones found. Check your connection and try again.'; list.append(empty); return; }
  state.devices.forEach((device) => {
    const button = document.createElement('button'); button.className = 'device-item';
    const label = document.createElement('span'); const name = document.createElement('strong'); const detail = document.createElement('small');
    name.textContent = device.model || device.serial; detail.textContent = `${device.source === 'mdns' || device.port ? 'Wi-Fi' : 'USB'} · ${device.state === 'device' ? 'Available' : device.state}`;
    label.append(name, detail); button.append(label); const arrow = document.createElement('span'); arrow.textContent = '›'; button.append(arrow);
    button.addEventListener('click', async () => { cancelReconnect(); await selectDevice(device); show('home'); message(device.state === 'device' ? 'Your phone is ready.' : 'Approve debugging on your phone, then find devices again.'); }); list.append(button);
  });
}
let reconnectGeneration = 0;
let watchRequest = 0;
let watchApps = [];

function cancelReconnect() {
  reconnectGeneration += 1;
  state.reconnecting = false;
  render();
}

async function connectForMirror(device) {
  if (device.source === 'mdns') await call('connect_device', { ip: device.ip, port: device.port });
  if (device.source === 'adb' && device.state !== 'device') throw new Error('Approve debugging on your phone first.');
}

function renderWatchApps() {
  const search = el('watch-search').value.trim().toLocaleLowerCase();
  const list = el('watch-apps');
  const matches = watchApps.filter(({ name, package: id }) =>
    name.toLocaleLowerCase().includes(search) || id.toLowerCase().includes(search));
  list.replaceChildren(...matches.map(({ name, package: id }) => {
    const button = document.createElement('button');
    button.className = 'device-item';
    const label = document.createElement('strong');
    label.textContent = name;
    const arrow = document.createElement('span');
    arrow.textContent = '›';
    arrow.setAttribute('aria-hidden', 'true');
    button.append(label, arrow);
    button.addEventListener('click', () => startWatch(id));
    return button;
  }));
  el('watch-status').textContent = matches.length ? '' : search ? 'No apps match your search.' : 'No launchable apps found.';
}

function openWatch() {
  cancelReconnect();
  watchRequest += 1;
  el('watch-open-apps').hidden = false;
  el('watch-phone').disabled = false;
  el('watch-search-card').hidden = true;
  el('watch-apps').replaceChildren();
  el('watch-retry').hidden = true;
  el('watch-status').textContent = '';
  show('watch-picker');
}

async function loadWatchApps() {
  const device = state.selected;
  if (!device || state.active || state.starting) return;
  const request = ++watchRequest;
  watchApps = [];
  el('watch-search').value = '';
  el('watch-search').disabled = true;
  el('watch-apps').replaceChildren();
  el('watch-retry').hidden = true;
  el('watch-open-apps').hidden = true;
  el('watch-phone').disabled = true;
  el('watch-search-card').hidden = false;
  el('watch-status').textContent = 'Getting apps from your phone…';
  try {
    await connectForMirror(device);
    if (request !== watchRequest || el('watch-picker').hidden) return;
    const apps = await call('list_watch_apps', { serial: device.serial });
    if (request !== watchRequest || el('watch-picker').hidden) return;
    watchApps = apps.sort((first, second) => first.name.localeCompare(second.name));
    el('watch-search').disabled = !watchApps.length;
    renderWatchApps();
  } catch (error) {
    if (request !== watchRequest || el('watch-picker').hidden) return;
    el('watch-status').textContent = error.message;
    el('watch-retry').hidden = false;
    log(error.message);
  } finally {
    if (request === watchRequest) el('watch-phone').disabled = false;
  }
}

function startWatch(packageName = null) {
  const phoneScreenOff = el('watch-screen-off').checked;
  show('home');
  void start(true, state.selected, packageName, phoneScreenOff, !packageName);
}

function requestPhoneUnlock(device, failure = '') {
  const dialog = el('phone-unlock');
  const form = el('phone-unlock-form');
  const pin = el('phone-pin');
  const status = el('phone-unlock-status');
  const submit = el('submit-phone-pin');
  const fallback = el('unlock-on-phone');
  const retry = el('retry-phone-pin');
  const retryText = retry.textContent;
  pin.value = '';
  el('remember-phone-pin').checked = false;
  fallback.disabled = false;
  const showResult = (message) => {
    el('phone-pin-fields').hidden = !!message;
    pin.disabled = !!message;
    submit.hidden = !!message;
    submit.disabled = false;
    retry.hidden = !message;
    retry.disabled = false;
    retry.textContent = retryText;
    status.textContent = message;
  };
  showResult(failure);
  dialog.returnValue = 'cancel';
  return new Promise((resolve) => {
    form.onsubmit = async (event) => {
      event.preventDefault();
      const value = pin.value;
      pin.value = '';
      pin.disabled = true;
      submit.disabled = true;
      fallback.disabled = true;
      status.textContent = 'Unlocking…';
      try {
        await call('submit_phone_pin', {
          serial: device.serial,
          pin: value,
          remember: el('remember-phone-pin').checked,
        });
        dialog.close('continue');
      } catch (error) {
        showResult(error.message);
        fallback.disabled = false;
      }
    };
    retry.onclick = async () => {
      retry.disabled = true;
      fallback.disabled = true;
      retry.textContent = 'Checking…';
      status.textContent = 'Checking the phone’s PIN screen…';
      try {
        const result = await call('prepare_phone_unlock', { serial: device.serial, keypadVisible: true });
        if (result === 'ready') {
          dialog.close('continue');
          return;
        }
        showResult('');
        pin.focus();
      } catch (error) {
        showResult(error.message);
      } finally {
        fallback.disabled = false;
      }
    };
    fallback.onclick = () => dialog.close('manual');
    dialog.oncancel = (event) => {
      if (fallback.disabled) event.preventDefault();
    };
    dialog.onclose = () => {
      pin.value = '';
      resolve(dialog.returnValue);
    };
    dialog.showModal();
  });
}

async function unlockForMirror(device, explicit = false) {
  let locked;
  if (!explicit) {
    try {
      locked = await call('check_phone_lock', { serial: device.serial });
    } catch (error) {
      log(error.message);
    }
  }
  if (locked === false) return 'continue';
  message('Opening the phone’s PIN keypad…');
  try {
    const result = await call('prepare_phone_unlock', { serial: device.serial });
    return result === 'ready' ? 'continue' : await requestPhoneUnlock(device);
  } catch (error) {
    return requestPhoneUnlock(device, error.message);
  }
}

async function start(watch = false, device = state.selected, packageName = null, phoneScreenOff = false, offerUnlock = false) {
  if (!device || state.active || state.starting) return;
  cancelReconnect();
  state.starting = true;
  render();
  try {
    message('Connecting to your phone…');
    await connectForMirror(device);
    const unlock = offerUnlock ? await unlockForMirror(device, offerUnlock === 'explicit') : 'continue';
    if (unlock !== 'continue' && unlock !== 'manual') {
      message('Your phone is ready to connect.');
      return;
    }
    state.settings.last_device = device.serial;
    await save();
    const turnOffDisplay = unlock === 'continue' && (!watch || phoneScreenOff);
    await call(watch ? 'start_watch' : 'start_mirror', watch
      ? { serial: device.serial, actualSize: false, package: packageName, phoneScreenOff: turnOffDisplay }
      : { serial: device.serial, preset: state.settings.quality, phoneScreenOff: turnOffDisplay });
  } catch (error) {
    message(error.message, true);
    log(error.message);
  } finally {
    state.starting = false;
    render();
  }
}

async function reconnect(serial, watch = false, packageName = null, phoneScreenOff = false) {
  const generation = ++reconnectGeneration;
  state.reconnecting = true;
  render();
  message('Waiting for your phone…');
  for (let attempt = 0; attempt < 8; attempt += 1) {
    if (attempt > 0) await new Promise((resolve) => setTimeout(resolve, 2500));
    if (generation !== reconnectGeneration || state.active) return;
    let devices = [];
    try { devices = await call('list_devices'); } catch (error) { log(error.message); }
    if (generation !== reconnectGeneration || state.active) return;
    const phone = devices.find((device) => device.serial === serial);
    if (phone?.state === 'device') {
      await selectDevice(phone, false);
      if (!packageName) {
        let locked;
        try { locked = await call('check_phone_lock', { serial }); } catch (error) { log(error.message); }
        if (generation !== reconnectGeneration || state.active) return;
        if (locked === true) {
          cancelReconnect();
          message('Your phone is locked. Choose Start Mirroring to unlock.');
          return;
        }
      }
      if (generation !== reconnectGeneration || state.active) return;
      await start(watch, phone, packageName, phoneScreenOff);
      return;
    }
    if (phone?.state === 'unauthorized') {
      cancelReconnect();
      message('Unlock your phone and approve the debugging request.');
      return;
    }
  }
  cancelReconnect();
  message('Your phone is unavailable. Reconnect it and choose Find devices.');
}

async function stop() {
  if (state.reconnecting) {
    cancelReconnect();
    message('Reconnect canceled.');
    return;
  }
  try { await call('stop_mirror'); message('Closing the mirror…'); }
  catch (error) { message(error.message, true); }
}

function fields() { return { ip: el('ip').value.trim(), port: el('port').value.trim(), pairPort: el('pair-port').value.trim(), code: el('pair-code').value.trim() }; }
let pairingSetupIp = null;

function offerPinSetup(device) {
  const dialog = el('pair-phone-unlock');
  const form = el('pair-phone-unlock-form');
  const pin = el('pair-phone-pin');
  const status = el('pair-phone-unlock-status');
  const submit = el('save-pair-phone-pin');
  const skip = el('skip-pair-phone-pin');
  pin.value = '';
  status.textContent = '';
  dialog.returnValue = 'skip';
  return new Promise((resolve) => {
    form.onsubmit = async (event) => {
      event.preventDefault();
      const value = pin.value;
      pin.value = '';
      pin.disabled = submit.disabled = skip.disabled = true;
      status.textContent = 'Saving…';
      try {
        await call('save_phone_pin', { serial: device.serial, pin: value });
        dialog.close('saved');
      } catch (error) {
        status.textContent = error.message;
      } finally {
        pin.disabled = submit.disabled = skip.disabled = false;
        if (dialog.open) pin.focus();
      }
    };
    skip.onclick = () => dialog.close('skip');
    dialog.oncancel = (event) => { if (submit.disabled) event.preventDefault(); };
    dialog.onclose = () => {
      pin.value = '';
      resolve(dialog.returnValue === 'saved');
    };
    dialog.showModal();
  });
}

async function pair() {
  const { ip, pairPort, code } = fields();
  if (!ip || !/^\d{1,5}$/.test(pairPort) || !/^\d{6}$/.test(code) || Number(pairPort) < 1 || Number(pairPort) > 65535) { el('setup-message').textContent = 'Enter the phone IP, pairing port, and six-digit code.'; return; }
  el('pair').disabled = el('connect').disabled = true;
  el('setup-message').textContent = 'Pairing…';
  pairingSetupIp = null;
  try {
    await call('pair_device', { ip, port: pairPort, code });
    pairingSetupIp = ip;
    el('pair-code').value = '';
    state.settings.ip = ip;
    state.settings.pair_port = pairPort;
    await save();
    el('setup-message').textContent = 'Paired. Enter the connection port from the main Wireless debugging screen to finish setup.';
  }
  catch (error) { el('setup-message').textContent = `Couldn’t pair: ${error.message}`; log(error.message); }
  finally { el('pair').disabled = el('connect').disabled = false; }
}
async function connect() {
  const { ip, port } = fields();
  if (!ip || !/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535) { el('setup-message').textContent = 'Enter the phone IP and connection port.'; return; }
  el('connect').disabled = el('pair').disabled = true;
  el('setup-message').textContent = 'Connecting…';
  try {
    await call('connect_device', { ip, port });
    state.settings.ip = ip;
    state.settings.connect_port = port;
    await save();
    await discover({ silent: true });
    const exact = state.devices.find((d) => d.serial === `${ip}:${Number(port)}` && d.source === 'adb' && d.state === 'device');
    let pinSaved = false;
    if (exact) {
      await selectDevice(exact);
      if (pairingSetupIp === ip) {
        pairingSetupIp = null;
        pinSaved = await offerPinSetup(exact);
      }
    }
    show('home');
    message(pinSaved ? 'PIN saved. Your phone is ready to mirror.' : exact ? 'Your phone is ready.' : 'Connected. Find devices to select your phone.');
  }
  catch (error) { el('setup-message').textContent = `Couldn’t connect: ${error.message}`; log(error.message); }
  finally { el('connect').disabled = el('pair').disabled = false; }
}
async function sendFiles() {
  const device = state.selected;
  if (device?.source !== 'adb' || device.state !== 'device') return;
  const button = el('send-files');
  button.disabled = true;
  button.textContent = 'Sending files…';
  try {
    const result = await call('send_files', { serial: device.serial });
    if (!result) return;
    const partial = result.sent !== result.total;
    message(
      result.sent
        ? `Sent ${result.sent} of ${result.total} files to ${result.folder}.`
        : 'No files were sent. Check the connection and try again.',
      partial,
    );
    result.errors.filter(Boolean).forEach(log);
  } catch (error) {
    message(`Couldn’t send files. ${error.message}`, true);
    log(error.message);
  } finally {
    button.disabled = false;
    button.textContent = 'Send Files';
  }
}

function wire() {
  el('send-files').addEventListener('click', sendFiles);
  el('minimize').addEventListener('click', () => currentWindow.minimize()); el('close').addEventListener('click', () => currentWindow.close());
  el('help-open').addEventListener('click', () => show('setup')); el('settings-open').addEventListener('click', () => show('settings')); el('choose-device').addEventListener('click', () => { renderDeviceList(); show('devices'); });
  document.querySelectorAll('[data-back]').forEach((button) => button.addEventListener('click', () => show('home')));
  el('refresh').addEventListener('click', () => discover()); el('usb-refresh').addEventListener('click', async () => { await discover(); show('home'); }); el('list-refresh').addEventListener('click', () => discover());
  el('start').addEventListener('click', () => start(false, state.selected, null, false, true)); el('watch').addEventListener('click', openWatch); el('stop').addEventListener('click', stop);
  el('unlock-from-pc').addEventListener('click', () => start(false, state.selected, null, false, 'explicit'));
  el('watch-phone').addEventListener('click', () => startWatch());
  el('watch-open-apps').addEventListener('click', loadWatchApps);
  el('watch-retry').addEventListener('click', loadWatchApps);
  el('watch-search').addEventListener('input', renderWatchApps);
  el('check-lock').addEventListener('click', async () => {
    const button = el('check-lock');
    const result = el('lock-check-status');
    const device = state.selected;
    if (!device) { result.textContent = 'Find and authorize your phone first.'; return; }
    button.disabled = true;
    result.textContent = 'Checking…';
    try {
      await connectForMirror(device);
      const locked = await call('check_phone_lock', { serial: device.serial });
      result.textContent = locked === null ? 'Lock-screen state unavailable.'
        : locked ? 'Android lock screen is showing.' : 'Android lock screen is clear.';
    } catch (error) {
      result.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
  el('forget-phone-pin').addEventListener('click', async () => {
    const button = el('forget-phone-pin');
    const status = el('saved-pin-status');
    const device = state.selected;
    if (!device) { status.textContent = 'Find and authorize your phone first.'; return; }
    button.disabled = true;
    try {
      await connectForMirror(device);
      await call('forget_phone_pin', { serial: device.serial });
      status.textContent = 'Saved PIN cleared for this phone.';
    } catch (error) {
      status.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
  el('save-phone-pin-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const button = el('save-phone-pin');
    const input = el('saved-phone-pin');
    const status = el('saved-pin-status');
    const device = state.selected;
    if (!device) { status.textContent = 'Find and authorize your phone first.'; return; }
    const pin = input.value;
    input.value = '';
    button.disabled = true;
    status.textContent = 'Saving…';
    try {
      await connectForMirror(device);
      await call('save_phone_pin', { serial: device.serial, pin });
      status.textContent = 'PIN saved on this PC. Lock your phone and choose Unlock from PC to test it.';
    } catch (error) {
      status.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
  el('pair').addEventListener('click', pair); el('connect').addEventListener('click', connect);
  el('resume-mirroring').addEventListener('change', async (event) => {
    state.settings.resume_mirroring = event.target.checked;
    if (!event.target.checked && state.reconnecting) {
      cancelReconnect();
      message('Reconnect canceled.');
    }
    await save();
  });
  el('quality').addEventListener('change', async (event) => { state.settings.quality = event.target.value; await save(); });
}
async function init() {
  wire();
  await window.__TAURI__.event.listen('mirror-started', () => { state.active = true; render(); message('Connecting…'); });
  await window.__TAURI__.event.listen('mirror-fps', ({ payload }) => log(`Playback · ${payload}`));
  await window.__TAURI__.event.listen('mirror-note', ({ payload }) => { message(payload); log(payload); });
  await window.__TAURI__.event.listen('mirror-ready', async () => { state.active = true; render(); message('Mirroring your phone.'); log('Video stream ready'); try { state.minimizedForMirror = true; await currentWindow.minimize(); } catch (error) { state.minimizedForMirror = false; log(error.message || String(error)); } });
  await window.__TAURI__.event.listen('mirror-ended', async ({ payload }) => {
    state.active = false;
    render();
    if (payload.failed && payload.package && !payload.disconnected) {
      message('Couldn’t open the app on the virtual display. Try Mirror Phone in Watch on Monitor.', true);
    } else {
      message(payload.disconnected ? 'Phone disconnected.' : 'Mirroring ended.');
    }
    log(payload.message);
    if (state.minimizedForMirror) {
      state.minimizedForMirror = false;
      try { await currentWindow.unminimize(); } catch (error) { log(error.message || String(error)); }
    }
    if (payload.disconnected && state.settings.resume_mirroring && !state.active) {
      void reconnect(payload.serial, payload.watch, payload.package, payload.phone_screen_off);
    }
  });
  try { state.settings = { ...defaults, ...(await call('get_settings')) }; } catch { state.settings = { ...defaults }; }
  el('ip').value = state.settings.ip; el('port').value = state.settings.connect_port; el('pair-port').value = state.settings.pair_port; el('quality').value = state.settings.quality;
  el('resume-mirroring').checked = state.settings.resume_mirroring;
  await discover({ silent: true });
  if (state.settings.resume_mirroring && state.settings.last_device && !state.active && !state.starting) {
    void reconnect(state.settings.last_device);
  }
}
window.addEventListener('DOMContentLoaded', init);
