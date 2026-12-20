(function (global) {
  'use strict';

  const t = text => global.SimpleAdmin && global.SimpleAdmin.Lang ? global.SimpleAdmin.Lang.t(text) : text;
  const statusNames = { ok: '链路正常', timeout: '应答超时', dns_error: 'DNS 解析失败', permission_error: 'ICMP 权限不足', unavailable: '网络不可达', pending: '等待采样' };
  const number = value => value === null || value === undefined || !Number.isFinite(Number(value)) ? '--' : Number(value).toFixed(1);
  const clock = value => new Date(value).toLocaleTimeString('en-GB', { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const bytes = value => {
    if (value === null || value === undefined || !Number.isFinite(value)) return '--';
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let index = 0;
    while (value >= 1024 && index < units.length - 1) { value /= 1024; index++; }
    return (index ? value.toFixed(1) : Math.round(value)) + ' ' + units[index];
  };

  function chartOptions(snapshot, radio, colors, compact) {
    const axis = { axisLine: { show: false }, axisTick: { show: false }, axisLabel: { color: colors.muted, fontSize: 11 }, splitLine: { lineStyle: { color: colors.border, type: 'dashed' } } };
    const base = () => ({
      animation: false,
      textStyle: { fontFamily: 'Microsoft YaHei, sans-serif' },
      grid: { top: 54, bottom: 34, left: 54, right: 50 },
      legend: { top: 6, left: 20, itemWidth: 8, itemHeight: 8, icon: 'circle', textStyle: { color: colors.text, fontSize: 12 } },
      tooltip: { trigger: 'axis', renderMode: 'richText', confine: true, backgroundColor: colors.surface, borderColor: colors.border, textStyle: { color: colors.text, fontSize: 12 }, formatter(params) {
        if (!params.length) return '';
        return clock(params[0].value[0]) + '\n' + params.map(item => item.seriesName + '  ' + (item.seriesName === t('失败') ? t(statusNames[item.value[2]] || '检测失败') : number(item.value[1]))).join('\n');
      } },
      xAxis: { ...axis, type: 'time', min: snapshot.serverTime - 300000, max: snapshot.serverTime, splitNumber: compact ? 3 : 5, splitLine: { show: false }, axisLabel: { ...axis.axisLabel, formatter: value => clock(value).slice(0, 5), hideOverlap: true } }
    });
    const line = (name, data, color, axisIndex = 0) => ({ name, type: 'line', data, yAxisIndex: axisIndex, showSymbol: data.filter(item => item[1] !== null).length < 2, symbolSize: 5, connectNulls: false, smooth: false, lineStyle: { width: 2, color }, itemStyle: { color }, emphasis: { focus: 'series' } });
    const points = key => snapshot.signal.map(sample => [sample.time, sample[key]]);
    const range = (key, min, max) => {
      const values = snapshot.signal.map(sample => sample[key]).filter(value => value !== null && value !== undefined);
      return { min: Math.min(min, ...values.map(value => Math.floor(value / 10) * 10)), max: Math.max(max, ...values.map(value => Math.ceil(value / 10) * 10)) };
    };
    const signal = {
      ...base(),
      legend: { ...base().legend, data: ['RSRP', 'SINR'] },
      yAxis: [
        { ...axis, type: 'value', name: 'RSRP (dBm)', nameTextStyle: { color: '#0a84ff', fontSize: 11 }, ...range('rsrp' + radio, -140, -40), position: 'left' },
        { ...axis, type: 'value', name: 'SINR (dB)', nameTextStyle: { color: '#30c75e', fontSize: 11 }, ...range('sinr' + radio, -20, 40), position: 'right', splitLine: { show: false } }
      ],
      series: [line('RSRP', points('rsrp' + radio), '#0a84ff'), line('SINR', points('sinr' + radio), '#30c75e', 1)]
    };
    const temperature = {
      ...base(), grid: { top: 54, bottom: 34, left: 46, right: 22 },
      yAxis: { ...axis, type: 'value', name: '°C', min: value => Number.isFinite(value.min) ? Math.floor((value.min - 3) / 5) * 5 : 20, max: value => Number.isFinite(value.max) ? Math.ceil((value.max + 3) / 5) * 5 : 80 },
      series: [{ ...line(t('温度'), points('temperature'), '#ff9500'), areaStyle: { color: '#ff9500', opacity: 0.07 } }]
    };
    const ping = {
      ...base(), grid: { top: 54, bottom: 32, left: 48, right: 24 },
      yAxis: { ...axis, type: 'value', name: 'ms', min: 0 },
      series: [
        line(t('延迟'), snapshot.ping.map(sample => [sample.time, sample.rtt]), '#0a84ff'),
        line(t('抖动'), snapshot.ping.map(sample => [sample.time, sample.jitter]), '#30c75e'),
        { name: t('失败'), type: 'scatter', symbolSize: 7, itemStyle: { color: '#ff3b30' }, data: snapshot.ping.filter(sample => sample.status !== 'ok').map(sample => [sample.time, 0, sample.status]) }
      ]
    };
    const trafficPoints = snapshot.traffic || [];
    const peak = Math.max(0, ...trafficPoints.flatMap(p => [p.download || 0, p.upload || 0]));
    const divisor = peak >= 1048576 ? 1048576 : peak >= 1024 ? 1024 : 1;
    const unit = divisor === 1048576 ? 'MB/s' : divisor === 1024 ? 'KB/s' : 'B/s';
    const traffic = {
      ...base(), grid: { top: 54, bottom: 32, left: 58, right: 24 },
      yAxis: { ...axis, type: 'value', name: unit, min: 0, max: value => Math.max(Math.ceil(value.max * 1.15), 1) },
      series: [
        line(t('下载'), trafficPoints.map(p => [p.time, p.download === null ? null : p.download / divisor]), '#0a84ff'),
        line(t('上传'), trafficPoints.map(p => [p.time, p.upload === null ? null : p.upload / divisor]), '#30c75e')
      ]
    };
    return { signal, temperature, ping, traffic };
  }

  function availableRadioModes(snapshot) {
    const latest = snapshot.signal[snapshot.signal.length - 1];
    return latest ? ['NR', 'LTE'].filter(radio => ['rsrp', 'sinr'].some(key => latest[key + radio] !== null && latest[key + radio] !== undefined && Number.isFinite(latest[key + radio]))) : [];
  }
  function mergeSnapshot(previous, data) {
    if (!data.delta || !previous.cursor || previous.cursor.stream !== data.cursor.stream || previous.generation !== data.generation) return data;
    const result = { ...data };
    for (const [key, limit] of [['ping', 300], ['signal', 150], ['traffic', 150]]) {
      const points = new Map(previous[key].map(point => [point.time, point]));
      for (const point of data[key]) points.set(point.time, point);
      result[key] = [...points.values()].filter(point => point.time > data.serverTime - 300000).sort((a, b) => a.time - b.time).slice(-limit);
    }
    if (result.ping.length) result.ping[0] = { ...result.ping[0], jitter: null };
    return result;
  }
  const defaultSchedule = { ping_enabled: true, ping_interval: 1, sample_enabled: true, sample_interval: 5 };
  // Poll the server about as often as new samples can appear, between 1 and 10 seconds.
  function pollDelay(schedule) {
    const intervals = [];
    if (schedule.ping_enabled) intervals.push(schedule.ping_interval);
    if (schedule.sample_enabled) intervals.push(schedule.sample_interval);
    return intervals.length ? Math.min(10, Math.max(1, Math.min(...intervals))) * 1000 : 10000;
  }
  // Rough cellular cost of the latency probe: 32-byte ICMP payload plus IPv4/ICMP headers, both ways.
  function pingDailyMegabytes(schedule) {
    return schedule.ping_enabled && schedule.ping_interval > 0 ? (86400 / schedule.ping_interval) * 120 / 1048576 : 0;
  }
  global.SimpleAdminMonitor = { chartOptions, number, statusNames, availableRadioModes, mergeSnapshot, pollDelay, pingDailyMegabytes };

  let mounted = false;
  function mount() {
    // The dashboard must own its DOM before Teleport inserts reactive summary cards.
    if (mounted || !global.SimpleAdmin.Vue.apps || !global.SimpleAdmin.Vue.apps['#dashboardApp']) return;
    const element = document.getElementById('monitorApp');
    if (!element) return;
    mounted = true;
    global.removeEventListener('simpleadmin:vue-mounted', mount);
    const charts = {};
    const rendered = {};
    let timer = null;
    let controller = null;
    let fetching = false;
    let failures = 0;
    let requestEpoch = 0;
    let app;
    const active = () => !document.hidden && !!document.querySelector('#page-dashboard.active');
    const stop = () => { clearTimeout(timer); timer = null; if (controller) controller.abort(); };
    const colors = () => {
      const style = getComputedStyle(document.documentElement);
      return Object.fromEntries(['muted', 'border', 'text', 'surface'].map(key => [key, style.getPropertyValue('--sa-' + key).trim()]));
    };
    const render = (force = true) => {
      if (!active()) return;
      const options = chartOptions(app.snapshot, app.radio, colors(), document.getElementById('trafficChart').clientWidth < 600);
      for (const key of ['signal', 'temperature', 'ping', 'traffic']) {
        const samples = app.snapshot[key === 'temperature' ? 'signal' : key];
        const stamp = (app.snapshot.cursor ? app.snapshot.cursor.stream : '') + ':' + app.snapshot.generation + ':' + app.radio + ':' + samples.length + ':' + (samples.length ? samples[samples.length - 1].time : 0);
        if (!force && rendered[key] === stamp) continue;
        rendered[key] = stamp;
        if (!charts[key]) charts[key] = global.SimpleAdminCharts.init(document.getElementById(key + 'Chart'));
        if (force) charts[key].resize();
        charts[key].setOption(options[key], { notMerge: true });
      }
    };
    const update = data => {
      app.snapshot = mergeSnapshot(app.snapshot, data);
      if (!app.targetDirty) app.targetInput = data.target;
      if (data.schedule && !app.scheduleDirty) app.scheduleForm = { ...data.schedule };
      const radios = availableRadioModes(app.snapshot);
      if (radios.length && !radios.includes(app.radio)) app.radio = radios[0];
      app.$nextTick(() => render(false));
    };
    app = global.Vue.createApp({
      data: () => ({ snapshot: { target: 'www.baidu.com', generation: 0, serverTime: Date.now(), ping: [], signal: [], traffic: [], trafficSummary: {}, summary: {}, mock: false, schedule: { ...defaultSchedule } }, radio: 'NR', targetInput: 'www.baidu.com', targetDirty: false, targetMessage: '', saving: false, error: '', settingsOpen: false, scheduleForm: { ...defaultSchedule }, scheduleDirty: false, scheduleMessage: '', scheduleError: false }),
      computed: {
        schedule() { return this.snapshot.schedule || defaultSchedule; },
        sampleLabel() { return this.schedule.sample_enabled ? this.schedule.sample_interval + ' 秒采样' : '后台采样已关闭'; },
        pingLabel() { return this.schedule.ping_enabled ? 'ICMP · ' + this.schedule.ping_interval + ' 秒采样' : '延迟监测已关闭'; },
        pingCost() { return pingDailyMegabytes(this.scheduleForm).toFixed(1); },
        availableRadios() { return availableRadioModes(this.snapshot); },
        latestPing() { return this.snapshot.ping[this.snapshot.ping.length - 1] || null; },
        latestSignal() { return this.snapshot.signal[this.snapshot.signal.length - 1] || null; },
        hasTraffic() { return (this.snapshot.traffic || []).some(p => p.download !== null); },
        trafficSummary() { return this.snapshot.trafficSummary || {}; },
        trafficShareLabel() { return t('下载') + ' ' + number(this.trafficSummary.downloadShare) + '%, ' + t('上传') + ' ' + number(this.trafficSummary.uploadShare) + '%'; },
        signalTime() { return this.latestSignal ? clock(this.latestSignal.time) : '等待采样'; },
        hasSignal() { return this.snapshot.signal.some(sample => sample['rsrp' + this.radio] !== null || sample['sinr' + this.radio] !== null); },
        hasTemperature() { return this.snapshot.signal.some(sample => sample.temperature !== null); },
        failedSamples() { return this.snapshot.ping.filter(sample => sample.status !== 'ok').length; }
      },
      methods: {
        number,
        metricTone(value, warning, danger, available = true) {
          if (!available || value === null || value === undefined || !Number.isFinite(Number(value))) return 'metric-neutral';
          return Number(value) >= danger ? 'metric-bad' : Number(value) >= warning ? 'metric-warn' : 'metric-good';
        },
        bytes,
        statusLabel(status) {
          if (!this.schedule.ping_enabled) return '延迟监测已关闭';
          return statusNames[status] || '等待采样';
        },
        editSchedule() { this.scheduleDirty = true; this.scheduleMessage = ''; },
        async saveSchedule() {
          if (this.saving) return;
          const form = this.scheduleForm;
          const body = { ping_enabled: !!form.ping_enabled, ping_interval: Math.round(Number(form.ping_interval)), sample_enabled: !!form.sample_enabled, sample_interval: Math.round(Number(form.sample_interval)) };
          if (!(body.ping_interval >= 1 && body.ping_interval <= 300) || !(body.sample_interval >= 2 && body.sample_interval <= 300)) {
            this.scheduleError = true;
            this.scheduleMessage = '延迟间隔为 1–300 秒，采样间隔为 2–300 秒';
            return;
          }
          this.saving = true;
          this.scheduleMessage = '';
          requestEpoch++;
          stop();
          const saveController = new AbortController();
          const deadline = setTimeout(() => saveController.abort(), 5000);
          try {
            const response = await fetch('/api/telemetry/schedule', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal: saveController.signal });
            if (response.status === 401) { global.location.replace('/login.html'); return; }
            if (!response.ok) throw new Error('监测设置保存失败，请重试');
            this.scheduleDirty = false;
            this.error = '';
            update(await response.json());
            this.scheduleError = false;
            this.scheduleMessage = '监测设置已保存';
          } catch (error) {
            this.scheduleError = true;
            this.scheduleMessage = error.name === 'AbortError' ? '请求超时，请确认设置是否已更新' : error.message;
          } finally {
            clearTimeout(deadline);
            this.saving = false;
            if (active()) this.refresh();
          }
        },
        setRadio(radio) { this.radio = radio; render(); },
        async refresh() {
          if (!active() || fetching || this.saving) return;
          clearTimeout(timer);
          fetching = true;
          controller = new AbortController();
          const epoch = requestEpoch;
          let timedOut = false;
          const deadline = setTimeout(() => { timedOut = true; if (controller) controller.abort(); }, 5000);
          try {
            const cursor = this.snapshot.cursor ? '?cursor=' + encodeURIComponent(JSON.stringify(this.snapshot.cursor)) : '';
            const response = await fetch('/api/telemetry' + cursor, { cache: 'no-store', signal: controller.signal });
            if (response.status === 401) { stop(); global.location.replace('/login.html'); return; }
            if (!response.ok) throw new Error('monitor request failed');
            const data = await response.json();
            if (epoch !== requestEpoch) return;
            this.error = '';
            failures = 0;
          update(data);
        } catch (error) {
          // stop() aborts on navigation; only failures and real timeouts are read errors.
            const cancelled = error.name === 'AbortError' && !timedOut;
            if (!cancelled && active() && epoch === requestEpoch) {
            failures = Math.min(failures + 1, 5);
            this.error = '无法读取监控数据';
          }
          } finally {
            clearTimeout(deadline);
            fetching = false;
            controller = null;
            if (active() && !this.saving) timer = setTimeout(() => this.refresh(), Math.min(30000, pollDelay(this.schedule) * 2 ** failures));
          }
        },
        async saveTarget() {
          if (this.saving) return;
          this.saving = true;
          this.targetMessage = '';
          requestEpoch++;
          stop();
          const saveController = new AbortController();
          const deadline = setTimeout(() => saveController.abort(), 5000);
          try {
            const response = await fetch('/api/telemetry/target', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ target: this.targetInput.trim() }), signal: saveController.signal });
            if (response.status === 401) { global.location.replace('/login.html'); return; }
            if (!response.ok) throw new Error(response.status === 400 ? '请输入有效域名或 IP，不包含协议、端口或路径' : '目标保存失败，请重试');
            this.targetDirty = false;
            this.error = '';
            update(await response.json());
            this.targetMessage = '目标已保存';
          } catch (error) {
            this.targetMessage = error.name === 'AbortError' ? '请求超时，请确认目标是否已更新' : error.message;
          } finally {
            clearTimeout(deadline);
            this.saving = false;
            if (active()) this.refresh();
          }
        }
      }
    }).mount(element);
    const visibility = () => { failures = 0; stop(); if (active()) { app.$nextTick(render); app.refresh(); } };
    global.addEventListener('simpleadmin:page-changed', visibility);
    global.addEventListener('simpleadmin:language-changed', render);
    document.addEventListener('visibilitychange', visibility);
    const observer = new ResizeObserver(() => { if (active()) render(); });
    observer.observe(element);
    const themeObserver = new MutationObserver(render);
    themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-bs-theme'] });
    global.addEventListener('pagehide', event => {
      stop();
      if (!event.persisted) { observer.disconnect(); themeObserver.disconnect(); Object.values(charts).forEach(chart => chart.dispose()); }
    });
    global.addEventListener('pageshow', event => { if (event.persisted) visibility(); });
    if (global.SimpleAdminIcons) global.SimpleAdminIcons();
    visibility();
  }
  global.addEventListener('simpleadmin:vue-mounted', mount);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mount, { once: true }); else mount();
})(window);
