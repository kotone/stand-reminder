const { invoke } = window.__TAURI__.tauri;
const { appWindow } = window.__TAURI__.window;
const { listen } = window.__TAURI__.event;

document.addEventListener('DOMContentLoaded', async () => {
    const toggleSwitch = document.getElementById('toggle-switch');
    const intervalInput = document.getElementById('interval');
    const statusText = document.getElementById('status-text');
    const closeBtn = document.getElementById('close-btn');
    const bgStyleSelect = document.getElementById('bg-style');
    const nextReminderEl = document.getElementById('next-reminder');
    let statusRequest = 0;

    // --- Window drag support ---
    // CSS `-webkit-app-region: drag` is unreliable on Windows with transparent Tauri windows.
    // Use Tauri's JS API instead for reliable window dragging.
    const container = document.querySelector('.container');
    const noDragSelectors = 'input, select, button, .switch, .close-btn, .card';
    container.addEventListener('mousedown', (e) => {
        // Don't start drag if user clicked on an interactive element
        if (e.target.closest(noDragSelectors)) return;
        appWindow.startDragging();
    });

    // 随机模式只从设置页中仍可选的主题里抽取。
    const ALL_THEMES = Array.from(bgStyleSelect?.options ?? [{ value: 'zen' }], option => option.value)
        .filter(value => value !== 'random');

    // 将随机主题解析权集中在此单一窗口：每次提醒启动或主题变更时
    // 重新决定本轮要展示的具体主题，写入 resolvedBgStyle 供 alert.js 只读。
    // 这样多个 alert 窗口永远读到同一个值，不存在竞态。
    function refreshResolvedTheme() {
        const style = localStorage.getItem('bgStyle') || 'zen';
        const resolved = style === 'random'
            ? ALL_THEMES[Math.floor(Math.random() * ALL_THEMES.length)]
            : style;
        localStorage.setItem('resolvedBgStyle', resolved);
    }

    // Load saved settings
    const savedInterval = localStorage.getItem('interval') || 45;
    const savedRunning = localStorage.getItem('isRunning');
    let savedBgStyle = localStorage.getItem('bgStyle') || 'zen';
    if (savedBgStyle !== 'random' && !ALL_THEMES.includes(savedBgStyle)) {
        savedBgStyle = 'zen';
        localStorage.setItem('bgStyle', savedBgStyle);
    }
    // First launch: savedRunning is null, default to false
    const isRunning = savedRunning === 'true';
    
    intervalInput.value = savedInterval;
    toggleSwitch.checked = isRunning;
    if (bgStyleSelect) {
        bgStyleSelect.value = savedBgStyle;
        bgStyleSelect.addEventListener('change', (e) => {
            localStorage.setItem('bgStyle', e.target.value);
            refreshResolvedTheme();
        });
    }

    // 初始化时解析一次（处理应用启动时 isRunning=true 的场景）
    refreshResolvedTheme();
    
    updateStatusText();

    // Apply start and stop in the order the backend processed them.
    const stoppedListener = listen('reminder-stopped', () => {
        toggleSwitch.checked = false;
        localStorage.setItem('isRunning', false);
        updateStatusText();
    });

    const startedListener = listen('reminder-started', (event) => {
        const { minutes, fromTray } = event.payload;
        toggleSwitch.checked = true;
        localStorage.setItem('isRunning', true);
        intervalInput.value = minutes;
        localStorage.setItem('interval', minutes);
        if (fromTray) {
            refreshResolvedTheme();
        }
        updateStatusText();
    });

    const timeListener = listen('reminder-time-changed', updateStatusText);
    await Promise.all([stoppedListener, startedListener, timeListener]);

    closeBtn.addEventListener('click', async () => {
        await appWindow.hide(); // Hide to tray
    });

    toggleSwitch.addEventListener('change', async (e) => {
        if (e.target.checked) {
            await startReminder();
        } else {
            await invoke('stop_reminder');
        }
    });

    intervalInput.addEventListener('change', (e) => {
        let val = parseInt(e.target.value);
        if (isNaN(val) || val < 1) val = 1;
        e.target.value = val;
        localStorage.setItem('interval', val);
        
        if (toggleSwitch.checked) {
            // Restart with new interval
            startReminder();
        } else {
            updateStatusText();
        }
    });

    async function updateStatusText() {
        const request = ++statusRequest;
        const container = document.querySelector('.status-container');
        if (toggleSwitch.checked) {
            statusText.textContent = `每 ${intervalInput.value} 分钟提醒一次`;
            if (container) container.classList.add('active');
            if (nextReminderEl) nextReminderEl.style.display = 'block';
            
            try {
                const { next_timestamp: nextTimestamp, pending } = await invoke('get_reminder_status');
                if (request !== statusRequest) return;
                if (pending) {
                    statusText.textContent = '正在提醒';
                    if (nextReminderEl) nextReminderEl.textContent = '右键托盘图标，选择“下一次”重新计时';
                } else if (nextTimestamp && nextReminderEl) {
                    const nextTime = new Date(nextTimestamp * 1000);
                    const hours = String(nextTime.getHours()).padStart(2, '0');
                    const mins = String(nextTime.getMinutes()).padStart(2, '0');
                    nextReminderEl.textContent = `下次提醒时间：${hours}:${mins}`;
                } else if (nextReminderEl) {
                    nextReminderEl.textContent = '下次提醒时间：--:--';
                }
            } catch (e) {
                console.error(e);
            }
        } else {
            statusText.textContent = '已停止';
            if (container) container.classList.remove('active');
            if (nextReminderEl) {
                nextReminderEl.style.display = 'none';
            }
        }
    }

    function startReminder() {
        const minutes = parseInt(intervalInput.value) || 45;
        return invoke('start_reminder', { minutes });
    }

    // Refresh next reminder time when window gets focus (e.g. after unlock)
    appWindow.onFocusChanged(({ payload: isFocused }) => {
        if (isFocused) {
            updateStatusText();
        }
    });

    if (isRunning && toggleSwitch.checked) {
        await startReminder();
    }
});
