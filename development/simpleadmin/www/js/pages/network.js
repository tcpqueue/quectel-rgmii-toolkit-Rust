function cellLocking() {
      return {
        // ---------- 状态 ----------
        isLoading: false,
        showModal: false,
        bandView: "LTE",
        countdown: 0,
        networkModeCell: "-",
        // 兼容现有绑定（10 组 EARFCN/PCI）
        earfcn1: null, pci1: null,
        earfcn2: null, pci2: null,
        earfcn3: null, pci3: null,
        earfcn4: null, pci4: null,
        earfcn5: null, pci5: null,
        earfcn6: null, pci6: null,
        earfcn7: null, pci7: null,
        earfcn8: null, pci8: null,
        earfcn9: null, pci9: null,
        earfcn10: null, pci10: null,
        scs: null,
        band: null,
        apn: "-",
        newApn: null,
        prefNetwork: "-",
        prefNetworkMode: null,
        nrModeControl: "-",
        cellNum: null,
        lte_bands: null,
        nsa_bands: null,
        sa_bands: null,
        locked_lte_bands: null,
        locked_nsa_bands: null,
        locked_sa_bands: null,
        currentNetworkMode: "-",
        updatedLockedBands: null,
        updatedLockedBandsByMode: { LTE: [], NSA: [], SA: [] },
        cellLockStatus: "未知",
        lockPersistence: 'temporary', lockAutoUnlock: true, lockBusy: false, lockMessage: '', lockRadios: [],
        lockTimer: null, lockEventsBound: false, lockRefreshBusy: false,
        lockLanguage: SimpleAdmin.Lang.getCurrentLanguage(),
        pdp: { contexts: [], ims: null, volte: null, sim_detect: null, sim_detect_level: null, roaming: null, sim_slot: null },
        pdpLoaded: false, pdpBusy: false, pdpMessage: '', pdpFailed: false,
        pdpForm: { open: false, editing: false, cid: '', type: 'IPV4V6', apn: '' },
        imsOptions: [{ value: 0, label: '跟随 MBN' }, { value: 1, label: '强制开启' }, { value: 2, label: '强制关闭' }],
        // ---------- PDP 上下文与网络功能开关 ----------
        tr(key) {
          return this.lockLanguage === 'zh-CN' ? key : SimpleAdmin.Lang.t(key);
        },
        pdpSummary() {
          if (!this.pdpLoaded) return '';
          const total = this.pdp.contexts.length;
          const active = this.pdp.contexts.filter((c) => c.active).length;
          return this.lockLanguage === 'zh-CN'
            ? `${total} 个上下文 · ${active} 个已激活`
            : `${total} contexts · ${active} active`;
        },
        async loadPdp(force = false) {
          try {
            const data = await SimpleAdmin.Api.networkData(force ? { action: 'pdp', force: '1' } : { action: 'pdp' });
            if (data && data.ok !== false && Array.isArray(data.contexts)) {
              this.pdp = Object.assign({}, this.pdp, data);
              this.pdpLoaded = true;
            }
          } catch (error) {
            this.pdpMessage = this.tr('读取失败') + (error && error.message ? ' · ' + error.message : '');
            this.pdpFailed = true;
          }
        },
        // Runs one change, reports it under the table and reloads the real state either way.
        async runPdp(params, confirmText, doneText, prefix = '') {
          if (this.pdpBusy) return null;
          if (confirmText && !window.confirm(this.tr(confirmText))) return null;
          this.pdpBusy = true;
          this.pdpFailed = false;
          this.pdpMessage = this.tr('正在执行...');
          try {
            const data = await SimpleAdmin.Api.networkData(params);
            if (!data || data.ok === false) {
              throw new Error((data && (data.error || data.response)) || '');
            }
            this.pdpMessage = prefix + this.tr(doneText || '已保存');
            return data;
          } catch (error) {
            const detail = String((error && error.message) || '').trim();
            this.pdpMessage = this.tr('操作失败') + (detail ? ' · ' + detail : '');
            this.pdpFailed = true;
            return null;
          } finally {
            await this.loadPdp(true);
            this.pdpBusy = false;
          }
        },
        newPdp() {
          const used = new Set(this.pdp.contexts.map((c) => c.cid));
          let cid = 1;
          while (used.has(cid) && cid < 42) cid++;
          this.pdpForm = { open: true, editing: false, cid: String(cid), type: 'IPV4V6', apn: '' };
        },
        editPdp(ctx) {
          const type = ['IP', 'IPV6', 'IPV4V6'].includes(ctx.type) ? ctx.type : 'IPV4V6';
          this.pdpForm = { open: true, editing: true, cid: String(ctx.cid), type, apn: ctx.apn || '' };
        },
        cancelPdp() {
          this.pdpForm.open = false;
        },
        async savePdp() {
          const cid = Number(this.pdpForm.cid);
          const apn = String(this.pdpForm.apn || '').trim();
          if (!Number.isInteger(cid) || cid < 1 || cid > 42) {
            this.pdpMessage = this.tr('CID 必须是 1–42');
            this.pdpFailed = true;
            return;
          }
          if (!/^[A-Za-z0-9._-]{0,100}$/.test(apn)) {
            this.pdpMessage = this.tr('APN 只能包含字母、数字、点、横线和下划线');
            this.pdpFailed = true;
            return;
          }
          const existing = this.pdp.contexts.find((c) => c.cid === cid);
          const confirmText = !this.pdpForm.editing && existing
            ? '该 CID 已存在，确定覆盖？'
            : (existing && existing.active ? '该 PDP 正在使用，模块可能拒绝修改，修改成功也会重新连接。继续？' : null);
          if (await this.runPdp({ action: 'pdp_save', cid: String(cid), pdpType: this.pdpForm.type, apn }, confirmText)) {
            this.pdpForm.open = false;
          }
        },
        deletePdp(ctx) {
          return this.runPdp(
            { action: 'pdp_delete', cid: String(ctx.cid) },
            ctx.active ? '该 PDP 正在使用，模块可能拒绝删除，建议先去激活。仍要删除？' : '确定删除这个 PDP 上下文？',
            '已删除',
            `CID ${ctx.cid} `
          );
        },
        togglePdp(ctx) {
          if (ctx.active) {
            return this.runPdp(
              { action: 'pdp_deactivate', cid: String(ctx.cid) },
              ctx.cid === 1 ? 'CID 1 通常是上网用的默认连接，去激活会断网。继续？' : '确定去激活这个 PDP？',
              '已去激活',
              `CID ${ctx.cid} `
            );
          }
          return this.runPdp({ action: 'pdp_activate', cid: String(ctx.cid) }, null, '已激活', `CID ${ctx.cid} `);
        },
        imsText() {
          const option = this.imsOptions.find((o) => o.value === this.pdp.ims);
          if (!option) return this.tr('不支持或读取失败');
          if (this.pdp.volte === null || this.pdp.volte === undefined) return this.tr(option.label);
          return this.tr(option.label) + ' · ' + this.tr(this.pdp.volte ? 'VoLTE 可用' : 'VoLTE 不可用');
        },
        setIms(mode) {
          return this.runPdp({ action: 'ims', mode: String(mode) }, 'IMS 设置在重启模块后生效，确定修改？', '已保存，重启模块后生效');
        },
        roamingText() {
          if (this.pdp.roaming === null || this.pdp.roaming === undefined) return this.tr('读取失败');
          return this.tr(({ 1: '已关闭（仅本网）', 3: '仅友好网络', 255: '已开启' })[this.pdp.roaming] || '已开启');
        },
        setRoaming(enabled) {
          return this.runPdp(
            { action: 'roaming', enabled: enabled ? '1' : '0' },
            enabled ? null : '关闭漫游后，在漫游网络下将无法上网。继续？'
          );
        },
        setSimDetect(enabled) {
          return this.runPdp({ action: 'sim_detect', enabled: enabled ? '1' : '0' }, null, '已保存，重启模块后生效');
        },
        setSimSlot(slot) {
          return this.runPdp({ action: 'sim_slot', slot: String(slot) }, '切换卡槽会断开当前网络，确定切换？', '已切换');
        },
        // 模块实际锁定（AT+QNWLOCK 查询）与已保存的持久化规则合起来，才能分清临时锁定和持久锁定。
        lockModule: { lte: null, nr: null },
        moduleLock(state) {
          return (this.lockModule || {})[state.radio] || null;
        },
        lockKind(state) {
          if (state.phase === 'fallback' || state.phase === 'fallback_error') return state.phase;
          const locked = !!this.moduleLock(state);
          if (locked) return state.persistent ? 'persistent' : 'temporary';
          return state.persistent ? 'pending' : 'unlocked';
        },
        lockStatusText(state) {
          const key = ({
            persistent: '持久锁定 · 重启后自动恢复',
            temporary: '临时锁定 · 重启后失效',
            pending: '持久锁定已保存 · 等待恢复',
            unlocked: '未锁定',
            fallback: '已超时回退，开机恢复已关闭',
            fallback_error: '回退失败，正在重试'
          })[this.lockKind(state)];
          return this.tr(key);
        },
        lockTone(state) {
          return ({ persistent: 'is-good', temporary: 'is-warn', pending: 'is-warn', fallback: 'is-bad', fallback_error: 'is-bad' })[this.lockKind(state)] || '';
        },
        // 显示成 “EARFCN/PCI” 或 “ARFCN/PCI · n78 · 30 kHz”。
        lockValuesText(state) {
          const v = this.moduleLock(state) || state.values;
          if (!v || !v.length) return '';
          if (state.radio === 'lte') {
            return Array.from({ length: v[0] }, (_, i) => `${v[1 + i * 2]}/${v[2 + i * 2]}`).join(', ');
          }
          return `${v[1]}/${v[0]} · n${v[3]} · ${v[2]} kHz`;
        },
        canUnlock(state) {
          return !!this.moduleLock(state) || state.persistent;
        },
        async refreshCellLocks() {
          if(this.lockRefreshBusy) return;
          this.lockRefreshBusy=true;
          try {const data=await SimpleAdmin.Api.networkData({action:'cell_lock_status'});this.lockRadios=data.radios||[];if(data.module)this.lockModule=data.module;} finally {this.lockRefreshBusy=false;}
        },
        async requestCellLock(params) {
          this.lockBusy=true;this.lockMessage='';
          try {
            const data=await SimpleAdmin.Api.networkData({persistence:this.lockPersistence,auto_unlock:this.lockAutoUnlock?'1':'0',...params});
            if(data.ok===false) throw new Error(data.error||data.response||'锁频失败');
            this.lockRadios=data.cell_lock.radios;this.lockMessage=data.warning||SimpleAdmin.Lang.t('已保存');
            this.refreshCellLocks().catch(()=>{});
            return data;
          } catch(error) {this.lockMessage=error.message;throw error;} finally {this.lockBusy=false;}
        },
        async restoreSavedLock(state) {
          const v=state.values;if(!v)return;
          const params=state.radio==='lte'?{action:'lock_lte_manual',cellNum:v[0],pairs:Array.from({length:v[0]},(_,i)=>v.slice(1+i*2,3+i*2).join(',')).join(';')}:{action:'lock_nr_manual',pci:v[0],earfcn:v[1],scs:v[2],band:v[3]};
          try {await this.requestCellLock({...params,persistence:'persistent',auto_unlock:state.auto_unlock?'1':'0'});}catch(_){}
        },
        async cancelSavedLock(state) {try {await this.requestCellLock({action:state.radio==='lte'?'unlock_lte':'unlock_nr'});}catch(_){}},
        bands: "获取频段中...",
        isGettingBands: false,
        pdpType: "-",
        newPdpType: null,
        nrModeControlCurrent: null,
        nrModeControlNew: null,
        _bandsFetchInFlight: {},
        _bandsRetryTimers: {},
        _bandsRetryCount: {},
        _initialized: false, networkReady: false, savingNetwork: false, scanPending: false, scanFailures: 0,
        _currentSettingsFetchInFlight: null,
        model: "-",
        _modelFetchInFlight: null,
        selectedCells: [],
        nr5g_cells: [],
        lte_cells: [],
        nr5g_cells_parsed: [],
        lte_cells_parsed: [],
        atcmd: "",
        nr5g_neighbourCells: [],
        lte_neighbourCells: [],
        nr5g_neighbourCellsParsed: [],
        lte_neighbourCellsParsed: [],
        neighbourCellsTableRows: [],
        cellScanMode: "Unspecified",
        neighbourCellsScanMode: "Unspecified",
        isLoading: false,
        isCellScanning: false,
        isneighbourScanning: false,
        resultDoneCell: false,
        resultDoneNeighbourCell: false,

        // 邻区扫描读 AT+QENG（约 1 秒，只含服务小区和 LTE 邻区）；完整扫描用 AT+QSCAN（几分钟）。
        scanKind: 'neighbour',
        scanError: '',
        scanNote: '',
        setScanKind(kind) {
          if (this.isLoading || this.lockBusy || this.scanKind === kind) return;
          this.scanKind = kind;
          this.showScanResult(kind);
        },
        // 扫描在后台进行，页面轮询 scan_status；每种扫描的最近结果在模块内存里保留 10 分钟。
        scanState: null, scanTimer: null, scanAge: null,
        async loadScanStatus() {
          if (this.scanPending || document.hidden) return;
          this.scanPending = true;
          try {
            this.applyScanStatus(await SimpleAdmin.Api.networkData({ action: 'scan_status' }), false);
            this.scanFailures = 0;
          } catch (error) {
            clearTimeout(this.scanTimer);
            if (++this.scanFailures >= 3) {
              this.isLoading = this.isCellScanning = false;
              this.scanNote = error.message || this.tr('读取失败');
            } else if (SimpleAdmin.Spa.current() === 'cells') {
              this.scanTimer = setTimeout(() => this.loadScanStatus(), this.scanFailures * 2000);
            }
          } finally { this.scanPending = false; }
        },
        applyScanStatus(data, started) {
          clearTimeout(this.scanTimer);
          const first = !this.scanState;
          this.scanState = data;
          const running = data && data.running;
          if (running) {
            this.isLoading = true;
            this.isCellScanning = true;
            this.scanKind = running.kind;
            if (running.kind === 'full') this.cellScanMode = running.mode;
            if (!document.hidden && SimpleAdmin.Spa.current()==='cells') this.scanTimer = setTimeout(() => this.loadScanStatus(), running.kind === 'neighbour' ? 700 : 3000);
            return;
          }
          const wasScanning = this.isCellScanning;
          this.isLoading = false;
          this.isCellScanning = false;
          if (wasScanning || started) {
            this.showScanResult(this.scanKind);
          } else if (first) {
            // 打开页面时显示最近一次仍有效的结果。
            const results = (data && data.results) || {};
            const latest = ['neighbour', 'full'].filter((k) => results[k]).sort((a, b) => results[b].finished - results[a].finished)[0];
            if (latest) {
              this.scanKind = latest;
              this.showScanResult(latest);
            }
          }
        },
        showScanResult(kind, matchMode) {
          const results = (this.scanState && this.scanState.results) || {};
          const result = results[kind];
          this.clearTableRowsBodyCellScan();
          this.scanError = '';
          this.scanAge = null;
          if (!result || (matchMode && result.mode !== this.cellScanMode)) return;
          if (kind === 'full') this.cellScanMode = result.mode;
          if (result.error) {
            this.scanError = this.tr('扫描失败') + ' · ' + result.error;
            return;
          }
          this.nr5g_cells_parsed = (result.cells && result.cells.nr5g_cells_parsed) || [];
          this.lte_cells_parsed = (result.cells && result.cells.lte_cells_parsed) || [];
          this.resultDoneCell = true;
          this.scanAge = { ms: this.scanState.now - result.finished, at: Date.now() };
        },
        onScanModeChange() {
          this.showScanResult('full', true);
        },
        scanAgeText() {
          if (!this.scanAge || !this.resultDoneCell) return '';
          const minutes = Math.floor((this.scanAge.ms + Date.now() - this.scanAge.at) / 60000);
          const when = minutes < 1 ? this.tr('刚刚扫描') : (this.lockLanguage === 'zh-CN' ? `${minutes} 分钟前扫描` : `Scanned ${minutes} min ago`);
          return when + ' · ' + this.tr('结果保留 10 分钟');
        },
        canStartScan() {
          return !this.isLoading && !this.lockBusy && (this.scanKind === 'neighbour' || ['Full Scan', 'LTE Only', 'NR5G Only'].includes(this.cellScanMode));
        },
        scanButtonText() {
          if (this.isCellScanning) return this.tr(this.scanKind === 'neighbour' ? '正在读取...' : '扫描中... 请稍候.');
          return this.tr(this.scanKind === 'neighbour' ? '读取邻区' : '开始扫描');
        },
        startCellScan() {
          this.clearTableRowsBodyCellScan();
          this.scanError = '';
          this.scanNote = '';
          this.scanAge = null;
          this.isLoading = true;
          this.isCellScanning = true;
          const params = this.scanKind === 'neighbour' ? { action: 'scan_start', kind: 'neighbour' } : { action: 'scan_start', kind: 'full', mode: this.cellScanMode };
          SimpleAdmin.Api.networkData(params)
            .then(data => {
              if (data && data.ok === false) throw new Error(data.error || data.response || '');
              this.applyScanStatus(data, true);
            })
            .catch(error => {
              this.scanError = this.tr('扫描失败') + (error && error.message ? ' · ' + error.message : '');
              this.isLoading = false;
              this.isCellScanning = false;
            });
        },
        scannedCellsForMode() {
          if (this.scanKind === 'neighbour' || this.cellScanMode === 'Full Scan') return [...this.nr5g_cells_parsed, ...this.lte_cells_parsed];
          if (this.cellScanMode === 'NR5G Only') return this.nr5g_cells_parsed;
          if (this.cellScanMode === 'LTE Only') return this.lte_cells_parsed;
          return [];
        },
        cellSource(cell) {
          return cell.role ? this.tr(cell.role) : cell.provider;
        },
        cellSelectionKey(cell) {
          return JSON.stringify([cell.type, cell.freq, cell.pci, cell.band].map(String));
        },
        // NR5G-SA 每次只能锁一个小区，LTE 最多 10 个；两种制式不能同时选。
        cellLockable(cell) {
          return cell.type !== 'NR5G' || !!cell.scs;
        },
        toggleCellSelection(cell) {
          if (this.lockBusy || this.isLoading || !cell) return;
          if (!this.cellLockable(cell)) {
            this.scanNote = this.tr('这个 5G 邻区的频段或子载波间隔不确定，不能直接锁定；可用完整扫描获取后再锁定。');
            return;
          }
          this.scanNote = '';
          const index = this.selectedCells.findIndex(selected => this.cellSelectionKey(selected) === this.cellSelectionKey(cell));
          if (index !== -1) {
            this.selectedCells.splice(index, 1);
          } else if (cell.type === 'NR5G' || this.selectedType() !== 'LTE') {
            this.selectedCells = [{ ...cell }];
          } else {
            this.selectedCells.push({ ...cell });
          }
        },
        selectedType() {
          return this.selectedCells.length ? this.selectedCells[0].type : null;
        },
        persistenceLabel() {
          return this.tr(this.lockPersistence === 'persistent' ? '持久' : '临时');
        },
        lockSelectedText() {
          if (this.lockLanguage !== 'zh-CN') {
            return SimpleAdmin.Lang.t(this.lockPersistence === 'persistent' ? '持久锁定所选' : '临时锁定所选');
          }
          return (this.lockPersistence === 'persistent' ? '持久锁定所选' : '临时锁定所选') + (this.selectedCells.length ? `（${this.selectedCells.length}）` : '');
        },
        isCellSelected(cell) {
          const key = this.cellSelectionKey(cell);
          return this.selectedCells.some(selected => this.cellSelectionKey(selected) === key);
        },
        // Bars drawn in the scan table; stronger RSRP lights more bars.
        signalBars(rsrp) {
          const value = Number(rsrp);
          const count = value >= -55 ? 5 : value >= -85 ? 4 : value >= -95 ? 3 : 2;
          return [[2, 20], [7, 16], [12, 12], [17, 8], [22, 4]].slice(0, count).map(([x, y]) => ({ x, y }));
        },
        clearCellScanData() {
          this.selectedCells = [];
          this.nr5g_cells = [];
          this.lte_cells = [];
          this.nr5g_cells_parsed = [];
          this.lte_cells_parsed = [];
        },
        clearTableRowsBodyCellScan() {
          this.clearCellScanData();
          this.resultDoneCell = false;
        },
        async lockSelectedCells() {
          if (this.lockBusy || this.isLoading) return;
          if (this.selectedCells.length === 0) {
            alert("请至少选择一个小区进行锁定.");
            return;
          }

          try {
            let params;
            const mode = this.selectedType() === 'NR5G' ? 'NR5G Only' : 'LTE Only';
            if (mode === "NR5G Only") {
              if (this.selectedCells.length !== 1) {
                alert('NR5G-SA 每次只能锁定一个小区');
                return;
              }
              const { earfcn1: earfcn, pci1: pci, scs, band } = this.getCellDetails(this.selectedCells[0]);
              params = { pci, earfcn, scs, band };
            } else {
              if (this.selectedCells.length > 10) {
                alert("最多只能选择 10 条小区进行锁定");
                return;
              }
              const cells = this.selectedCells.map(cell => this.getCellDetails(cell));
              params = { earfcn: cells.map(cell => cell.earfcn1).join(','), pci: cells.map(cell => cell.pci1).join(',') };
            }
            await this.requestCellLock({ action: 'lock_scanned_cells', mode, ...params });
            await this.startModalCountdown(3);
            await this.init();
          } catch (error) {
            this.lockMessage = error.message;
            console.error('发送锁定命令失败:', error);
          }
        },

        getCellDetails(selectedCell) {
          const type = selectedCell.type;
          const cell = this.scannedCellsForMode().find(c => c.type === type && this.cellSelectionKey(c) === this.cellSelectionKey(selectedCell));
          if (!cell) {
            throw new Error('找不到对应的小区，请重新扫描后选择');
          }

          // NR 的子载波间隔取扫描结果；填错可能导致模块死机，不使用默认值
          if (type === 'NR5G' && !cell.scs) {
            throw new Error('扫描结果缺少子载波间隔，无法锁定此小区，请重新扫描或手动锁定');
          }
          return {
            earfcn1: cell.freq,
            pci1: cell.pci,
            scs: cell.scs,
            band: cell.band
          };
        },

        // ---------- 工具函数 ----------
        sleep(ms) { return new Promise(r => setTimeout(r, ms)); },
        async startModalCountdown(seconds = 1) {
          this.showModal = true;
          this.countdown = seconds;
          while (this.countdown > 0) {
            await this.sleep(1000);
            this.countdown--;
          }
          this.showModal = false;
        },

        // ---------- 业务逻辑 ----------

        applyModelBands() {
          const bm = band_map.getBandsForModel(this.model, band_map.DEFAULTS);
          this.lte_bands = bm.lte;
          this.nsa_bands = bm.nsa;
          this.sa_bands = bm.sa;
        },

        renderBandCheckboxes() {
          this.applyModelBands();
          populateCheckboxes(
            this.lte_bands,
            this.nsa_bands,
            this.sa_bands,
            this.locked_lte_bands || '',
            this.locked_nsa_bands || '',
            this.locked_sa_bands || '',
            this
          );
          this.trackCheckboxChanges();
          updateButtonText();
        },

        bandModes() {
          return ['LTE', 'NSA', 'SA'];
        },

        lockedBandsLoaded(mode) {
          if (mode === 'LTE') return this.locked_lte_bands !== null;
          if (mode === 'NSA') return this.locked_nsa_bands !== null;
          if (mode === 'SA') return this.locked_sa_bands !== null;
          return this.bandModes().every(m => this.lockedBandsLoaded(m));
        },

        setLockedBandsForMode(mode, data) {
          if (mode === 'LTE') {
            this.locked_lte_bands = data.locked_lte_bands || '';
          } else if (mode === 'NSA') {
            this.locked_nsa_bands = data.locked_nsa_bands || '';
          } else if (mode === 'SA') {
            this.locked_sa_bands = data.locked_sa_bands || '';
          }
        },

        setAllLockedBands(data) {
          this.locked_lte_bands = data.locked_lte_bands || '';
          this.locked_nsa_bands = data.locked_nsa_bands || '';
          this.locked_sa_bands = data.locked_sa_bands || '';
        },

        scheduleBandsRetry(mode) {
          const retryMode = mode || 'ALL';
          const count = this._bandsRetryCount[retryMode] || 0;
          if (count >= 3) {
            return;
          }
          this._bandsRetryCount[retryMode] = count + 1;
          if (this._bandsRetryTimers[retryMode]) {
            clearTimeout(this._bandsRetryTimers[retryMode]);
          }
          this._bandsRetryTimers[retryMode] = setTimeout(() => {
            delete this._bandsRetryTimers[retryMode];
            if (!this.lockedBandsLoaded(retryMode)) {
              this.getSupportedBands(true, retryMode);
            }
          }, 1200);
        },

        async getSupportedBands(force = false, mode = 'ALL') {
          const selectedMode = String(mode || 'ALL').toUpperCase();

          // 已经拿过锁定频段时只重绘，不重复请求 AT。
          if (!force && this.lockedBandsLoaded(selectedMode)) {
            this.renderBandCheckboxes();
            return;
          }

          // 同一模式已有请求时，直接复用；单模式和全部模式互不影响。
          if (this._bandsFetchInFlight[selectedMode]) return this._bandsFetchInFlight[selectedMode];

          this.isGettingBands = true;

          const waitForResult = force ? '1' : '0';
          const payload = { action: 'bands', wait: waitForResult, force: force ? '1' : '0' };
          if (selectedMode !== 'ALL') payload.mode = selectedMode;

          this._bandsFetchInFlight[selectedMode] = SimpleAdmin.Api.networkData(payload)
            .then(data => {
              if (data.pending || data.error) {
                this.renderBandCheckboxes();
                this.scheduleBandsRetry(selectedMode);
                return;
              }
              if (selectedMode === 'ALL') {
                this.setAllLockedBands(data);
              } else {
                this.setLockedBandsForMode(selectedMode, data);
              }
              this._bandsRetryCount[selectedMode] = 0;
              this.renderBandCheckboxes();
            })
            .finally(() => {
              delete this._bandsFetchInFlight[selectedMode]; // 清空当前模式请求标记
              this.isGettingBands = Object.keys(this._bandsFetchInFlight).length > 0;
            });

          return this._bandsFetchInFlight[selectedMode];
        },
        async init() {
          if(!this.lockEventsBound){
            this.lockEventsBound=true;
            window.addEventListener('simpleadmin:language-changed',()=>{this.lockLanguage=SimpleAdmin.Lang.getCurrentLanguage();});
            const sync=()=>{
              const view=SimpleAdmin.Spa.current();
              if(!document.hidden && view==='cells'){
                this.refreshCellLocks().catch(()=>{});
                this.loadScanStatus();
                if(!this.lockTimer) this.lockTimer=setInterval(()=>this.refreshCellLocks().catch(()=>{}),5000);
              }else{
                clearTimeout(this.scanTimer);
                clearInterval(this.lockTimer);
                this.lockTimer=null;
              }
              if(!document.hidden && (view==='bands'||view==='cells')) this.loadFreqLock();
              else clearTimeout(this.freqTimer);
            };
            document.addEventListener('visibilitychange',sync);
            window.addEventListener('simpleadmin:page-changed',sync);sync();
          }
          // 初始化时，禁止用户操作（还没有准备好）
          this._initialized = this.networkReady = false;
          this.loadPdp(true);            // PDP 与功能开关独立加载，不阻塞频段查询
          this.loadMbn();

          await this.getModel();          // 先确定型号
          this.applyModelBands();        // 型号可用后立刻得到当前可用频段
          this.renderBandCheckboxes();   // 先显示 LTE / NR5G-NSA / NR5G-SA 三列
          const lockedBandsPromise = this.getSupportedBands(true, 'ALL'); // 随即强制发送 AT 查询当前已锁定频段
          await Promise.all([
            this.getCurrentSettings(),          // 获取当前网络状态，避免被首次频段查询影响
            lockedBandsPromise
          ]);
          //this.clearTableRowsBodyCellScan();

          // 初始化完成后，允许处理用户操作
          this._initialized = this.networkReady = true;
        },

        getBandCheckboxes(mode) {
          return document.querySelectorAll(`input.checkbox-band[data-band-mode="${mode}"]`);
        },

        trackCheckboxChanges(mode = null) {
          const modes = mode ? [mode] : this.bandModes();
          modes.forEach(m => {
            const newCheckedValues = [];
            this.getBandCheckboxes(m).forEach(cb => { if (cb.checked) newCheckedValues.push(cb.value); });
            this.updatedLockedBandsByMode[m] = newCheckedValues;
          });
          if (mode) {
            this.currentNetworkMode = mode;
            this.updatedLockedBands = this.updatedLockedBandsByMode[mode];
          }
        },

        toggleBandCheckboxes(mode) {
          const selectedMode = String(mode || this.currentNetworkMode || 'LTE').toUpperCase();
          const checkboxes = this.getBandCheckboxes(selectedMode);
          if (checkboxes.length === 0) return;

          let allChecked = true;
          checkboxes.forEach(cb => { if (!cb.checked) allChecked = false; });
          const targetChecked = !allChecked;

          checkboxes.forEach((checkbox) => {
            checkbox.checked = targetChecked;
          });
          this.trackCheckboxChanges(selectedMode);
          updateButtonText(selectedMode);
        },

        async getCurrentSettings() {
          // 如果请求正在进行中，直接返回
          if (this._currentSettingsFetchInFlight) return this._currentSettingsFetchInFlight;

          this._currentSettingsFetchInFlight = SimpleAdmin.Api.networkData({ action: 'settings' })
            .then(settings => {
              this.apn = settings.apn || '-';
              this.cellLockStatus = settings.cellLockStatus || '未知';
              this.lockRadios = settings.cell_lock?.radios || [];
              if (settings.cell_lock?.module) this.lockModule = settings.cell_lock.module;
              this.prefNetwork = settings.prefNetwork || '-';
              this.bands = settings.bands || '-';
              this.nrModeControlCurrent = settings.nrModeControlNum || null;
              this.nrModeControlNew = null;
              this.pdpType = settings.pdpType || '-';
            })
            .finally(() => {
              this._currentSettingsFetchInFlight = null; // 清空请求标记
            });
          return this._currentSettingsFetchInFlight;
        },

        invalidateLockedBands(mode) {
          if (mode === 'LTE') {
            this.locked_lte_bands = null;
          } else if (mode === 'NSA') {
            this.locked_nsa_bands = null;
          } else if (mode === 'SA') {
            this.locked_sa_bands = null;
          }
        },

        async lockSelectedBandsForMode(mode) {
          const selectedMode = String(mode || '').toUpperCase();
          if (!this.bandModes().includes(selectedMode)) {
            alert("频段模式无效");
            return;
          }
          this.trackCheckboxChanges(selectedMode);
          const newCheckedValues = this.updatedLockedBandsByMode[selectedMode] || [];
          if (newCheckedValues.length === 0) {
            alert("没有选中任何频段，请选择至少一个频段！");
            return;
          }
          this.bandGuardMessage = '';
          this.bandGuardFailed = false;
          let result = null;
          try {
            result = await SimpleAdmin.Api.networkData({ action: 'lock_bands', mode: selectedMode, values: newCheckedValues.join(':'), guard: this.bandGuard ? '1' : '0' });
            if (result && result.ok === false) throw new Error(result.error || result.response || '');
          } catch (error) {
            this.bandGuardFailed = true;
            this.bandGuardMessage = this.tr('锁定失败') + (error.message ? ' · ' + error.message : '');
            return;
          }
          this.invalidateLockedBands(selectedMode);
          if (result && result.guard) this.followBandGuard();
          await this.startModalCountdown(3);
          await Promise.all([
            this.getSupportedBands(true, selectedMode),
            this.getCurrentSettings()
          ]);
        },
        // ---------- 频段锁定保护：30 秒内无信号恢复原频段 ----------
        bandGuard: (() => { try { return localStorage.getItem('sa-band-guard') !== '0'; } catch (_) { return true; } })(),
        bandGuardMessage: '',
        bandGuardFailed: false,
        bandGuardTimer: null,
        setBandGuard(enabled) {
          this.bandGuard = enabled;
          try { localStorage.setItem('sa-band-guard', enabled ? '1' : '0'); } catch (_) {}
        },
        followBandGuard() {
          clearTimeout(this.bandGuardTimer);
          const poll = async () => {
            let status = null;
            try { status = await SimpleAdmin.Api.networkData({ action: 'band_guard' }); } catch (_) {}
            const phase = status && status.phase;
            if (phase === 'checking') {
              const left = Math.max(0, 30 - Math.round((Date.now() - status.started) / 1000));
              this.bandGuardMessage = this.tr('已锁定，正在确认能否找到小区') + (left ? ` · ${left} s` : '');
              this.bandGuardTimer = setTimeout(poll, 3000);
              return;
            }
            this.bandGuardFailed = phase === 'reverted' || phase === 'failed';
            this.bandGuardMessage = ({
              ok: this.tr('已锁定，信号正常'),
              reverted: this.tr('30 秒内找不到小区，已恢复原来的频段'),
              failed: this.tr('30 秒内找不到小区，恢复原频段失败，请手动点“恢复全部”'),
              cancelled: ''
            })[phase] || '';
            if (this.bandGuardFailed) {
              this.locked_lte_bands = null;
              this.locked_nsa_bands = null;
              this.locked_sa_bands = null;
              this.getSupportedBands(true, 'ALL');
            }
          };
          this.bandGuardTimer = setTimeout(poll, 1000);
        },
        // ---------- 5G 频点锁定 ----------
        // LTE 频点锁定在 RM520N-EU 上会让基带崩溃，所以只提供 NR。SCS 填错同样可能崩溃，后端会按频段校验。
        freq: { module: null, saved: null, phase: '', guard: 'idle', error: '', cell_lock_nr: false, allowed_bands: null },
        freqLoaded: false, freqLoading: false, freqBusy: false, freqMessage: '', freqFailed: false, freqTimer: null,
        freqEntries: [{ arfcn: '', scs: '' }],
        freqPersistence: 'temporary',
        async loadFreqLock() {
          if (this.freqLoading) return;
          this.freqLoading = true;
          try {
            const data = await SimpleAdmin.Api.networkData({ action: 'freq_lock' });
            if (data && data.ok !== false) this.freq = Object.assign({}, this.freq, data);
          } catch (error) {
            this.freqFailed = true;
            this.freqMessage = this.tr('读取失败') + (error.message ? ' · ' + error.message : '');
          } finally {
            this.freqLoading = false;
            this.freqLoaded = true;
          }
          clearTimeout(this.freqTimer);
          if (this.freq.guard === 'checking') {
            this.freqMessage = this.tr('已锁定，正在确认能否找到小区');
            this.freqFailed = false;
            if (!document.hidden && ['bands','cells'].includes(SimpleAdmin.Spa.current())) this.freqTimer = setTimeout(() => this.loadFreqLock(), 3000);
          } else if (this.freqFollow) {
            this.freqFollow = false;
            this.freqFailed = this.freq.guard === 'reverted' || this.freq.guard === 'failed';
            this.freqMessage = ({
              ok: this.tr('已锁定，信号正常'),
              reverted: this.tr('30 秒内找不到可用小区，已恢复锁定前的状态'),
              failed: this.tr('30 秒内找不到可用小区，恢复失败，请手动解锁')
            })[this.freq.guard] || this.freqMessage;
          }
        },
        freqFollow: false,
        freqLocked() {
          return Array.isArray(this.freq.module) && this.freq.module.length > 0;
        },
        freqStateText() {
          if (!this.freqLoaded) return this.tr('正在读取...');
          if (this.freq.module === null) return this.tr('读取失败');
          if (this.freq.phase === 'restore_failed') return this.tr('开机恢复失败');
          if (!this.freqLocked()) return this.tr(this.freq.saved ? '持久锁定已保存 · 等待恢复' : '未锁定');
          return this.tr(this.freq.saved ? '持久锁定 · 重启后自动恢复' : '临时锁定 · 重启后失效');
        },
        freqTone() {
          if (this.freq.phase === 'restore_failed') return 'is-bad';
          if (!this.freqLocked()) return this.freq.saved ? 'is-warn' : '';
          return this.freq.saved ? 'is-good' : 'is-warn';
        },
        freqListText(list) {
          return (list || []).map(([arfcn, scs]) => `${arfcn} · ${scs} kHz`).join(', ');
        },
        freqAllowedText() {
          const bands = this.freq.allowed_bands;
          return bands && bands.length ? bands.map((b) => 'n' + b).join(' ') : '-';
        },
        // FR1 频段下行 NR-ARFCN 范围与 SSB 子载波间隔（与后端相同的 3GPP 表），用于提示和默认值。
        freqBandTable: [[1,422000,434000,[15]],[2,386000,398000,[15]],[3,361000,376000,[15]],[5,173800,178800,[15,30]],[7,524000,538000,[15]],[8,185000,192000,[15]],[20,158200,164200,[15]],[25,386000,399000,[15]],[28,151600,160600,[15]],[38,514000,524000,[15,30]],[40,460000,480000,[15,30]],[41,499200,537999,[15,30]],[48,636667,646666,[30]],[66,422000,440000,[15,30]],[71,123400,130400,[15]],[77,620000,680000,[30]],[78,620000,653333,[30]],[79,693334,733333,[30]]],
        freqBands(arfcn) {
          const value = Number(arfcn);
          if (!Number.isInteger(value) || value <= 0) return [];
          const allowed = this.freq.allowed_bands;
          return this.freqBandTable.filter(([band, low, high]) => value >= low && value <= high && (!allowed || allowed.includes(band)));
        },
        freqHint(entry) {
          if (!String(entry.arfcn).trim()) return '';
          const bands = this.freqBands(entry.arfcn);
          if (!bands.length) return this.tr('不在可用频段内');
          // A TDD frequency that also lies in a disallowed FDD band (n41 and n7) crashed the modem.
          const tdd = (b) => [34, 38, 39, 40, 41, 46, 48, 77, 78, 79, 90].includes(b);
          const value = Number(entry.arfcn);
          const clash = this.freqBandTable.find(([band, low, high]) => value >= low && value <= high && !bands.some(([b]) => b === band) && bands.some(([b]) => tdd(b) !== tdd(band)));
          if (clash) return (this.lockLanguage === 'zh-CN' ? `也属于 n${clash[0]}，不可锁定` : `Also in n${clash[0]}; cannot be locked`);
          return bands.map(([band, , , scs]) => `n${band} · ${scs.join('/')} kHz`).join(', ');
        },
        // 填写频点后自动选上这个频段唯一允许的 SCS（如 n78 只能 30 kHz）。
        freqArfcnChanged(entry) {
          const bands = this.freqBands(entry.arfcn);
          if (!bands.length) return;
          const common = [15, 30].filter((scs) => bands.every(([, , , list]) => list.includes(scs)));
          if (!common.includes(Number(entry.scs))) entry.scs = common.length === 1 ? String(common[0]) : (common.includes(30) && bands.some(([b]) => [41, 77, 78, 79].includes(b)) ? '30' : '');
        },
        addFreqEntry(arfcn, scs) {
          if (this.freqEntries.length >= 32) return;
          const empty = this.freqEntries.find((e) => !String(e.arfcn).trim());
          if (arfcn !== undefined && this.freqEntries.some((e) => String(e.arfcn) === String(arfcn))) return;
          const entry = empty || { arfcn: '', scs: '' };
          if (arfcn !== undefined) { entry.arfcn = String(arfcn); entry.scs = scs ? String(scs) : ''; }
          if (!empty) this.freqEntries.push(entry);
          if (arfcn !== undefined && !entry.scs) this.freqArfcnChanged(entry);
        },
        removeFreqEntry(index) {
          this.freqEntries.splice(index, 1);
          if (!this.freqEntries.length) this.freqEntries.push({ arfcn: '', scs: '' });
        },
        // 扫描结果中的 5G 频点（带 SCS 的），可一键加入。
        freqSuggestions() {
          const seen = new Map();
          for (const cell of this.nr5g_cells_parsed || []) {
            if (cell.scs && !seen.has(cell.freq)) seen.set(cell.freq, { arfcn: cell.freq, scs: cell.scs, band: cell.band });
          }
          return Array.from(seen.values()).filter((s) => !this.freqEntries.some((e) => String(e.arfcn) === String(s.arfcn)));
        },
        async lockFreq() {
          const entries = this.freqEntries.filter((e) => String(e.arfcn).trim());
          if (!entries.length) { this.freqFailed = true; this.freqMessage = this.tr('请至少填写一个频点'); return; }
          if (entries.some((e) => !e.scs)) { this.freqFailed = true; this.freqMessage = this.tr('请为每个频点选择 SCS'); return; }
          if (!window.confirm(this.tr('锁定后模块只使用这些 5G 频点，找不到小区时会断网。继续？'))) return;
          this.freqBusy = true; this.freqFailed = false; this.freqMessage = this.tr('正在执行...');
          try {
            const data = await SimpleAdmin.Api.networkData({ action: 'freq_lock_set', entries: entries.map((e) => `${String(e.arfcn).trim()}:${e.scs}`).join(','), persistence: this.freqPersistence, guard: this.bandGuard ? '1' : '0' });
            if (!data || data.ok === false) throw new Error((data && (data.error || data.response)) || '');
            this.freqMessage = data.warning || this.tr('已锁定');
            this.freqFollow = this.bandGuard;
          } catch (error) {
            this.freqFailed = true;
            this.freqMessage = this.tr('锁定失败') + (error.message ? ' · ' + error.message : '');
          } finally {
            this.freqBusy = false;
            await this.loadFreqLock();
          }
        },
        async unlockFreq() {
          this.freqBusy = true; this.freqFailed = false; this.freqMessage = this.tr('正在执行...');
          try {
            const data = await SimpleAdmin.Api.networkData({ action: 'freq_unlock' });
            if (!data || data.ok === false) throw new Error((data && (data.error || data.response)) || '');
            this.freqMessage = this.tr('已解锁');
          } catch (error) {
            this.freqFailed = true;
            this.freqMessage = this.tr('操作失败') + (error.message ? ' · ' + error.message : '');
          } finally {
            this.freqBusy = false;
            await this.loadFreqLock();
          }
        },
        // ---------- 运营商配置（MBN） ----------
        mbn: { auto_select: null, profiles: [], policy_sa_bands: null, policy_lte_bands: null },
        mbnLoaded: false, mbnBusy: false, mbnMessage: '', mbnFailed: false, mbnRebootNeeded: false, mbnExpanded: false,
        // The module lists dozens of carrier profiles; by default only the active and selected ones.
        mbnShown() {
          if (this.mbnExpanded) return this.mbn.profiles;
          const current = this.mbn.profiles.filter((p) => p.active || p.selected);
          return current.length ? current : this.mbn.profiles;
        },
        async loadMbn(force = false) {
          try {
            const data = await SimpleAdmin.Api.networkData(force ? { action: 'mbn', force: '1' } : { action: 'mbn' });
            if (data && Array.isArray(data.profiles)) this.mbn = data;
          } catch (error) {
            this.mbnFailed = true;
            this.mbnMessage = this.tr('读取失败') + (error.message ? ' · ' + error.message : '');
          } finally {
            this.mbnLoaded = true;
          }
        },
        mbnActive() {
          return this.mbn.profiles.find((p) => p.active) || null;
        },
        mbnBands(list) {
          return list ? list.split(':').map((b) => 'n' + b).join(' ') : '-';
        },
        async runMbn(params, confirmText) {
          if (this.mbnBusy || (confirmText && !window.confirm(this.tr(confirmText)))) return;
          this.mbnBusy = true;
          this.mbnFailed = false;
          this.mbnMessage = this.tr('正在执行...');
          try {
            const data = await SimpleAdmin.Api.networkData(params);
            if (!data || data.ok === false) throw new Error((data && (data.error || data.response)) || '');
            this.mbnRebootNeeded = true;
            this.mbnMessage = this.tr('已保存，重启模块后生效');
          } catch (error) {
            this.mbnFailed = true;
            this.mbnMessage = this.tr('操作失败') + (error.message ? ' · ' + error.message : '');
          } finally {
            await this.loadMbn(true);
            this.mbnBusy = false;
          }
        },
        setMbnAutoSel(enabled) {
          return this.runMbn({ action: 'mbn_autosel', enabled: enabled ? '1' : '0' }, enabled ? null : '关闭自动选择后，换成其他运营商的 SIM 卡时不会自动切换配置。继续？');
        },
        selectMbn(profile) {
          return this.runMbn({ action: 'mbn_select', name: profile.name }, '将关闭自动选择并改用此配置，重启模块后生效。选错配置可能导致无法注册网络，继续？');
        },
        async rebootForMbn() {
          if (!window.confirm(this.tr('立即重启模块？网络会中断约 1 分钟。'))) return;
          try {
            await SimpleAdmin.Api.settingsData({ action: 'reboot' });
            this.mbnMessage = this.tr('模块正在重启，请约 1 分钟后刷新页面');
            this.mbnRebootNeeded = false;
          } catch (error) {
            this.mbnFailed = true;
            this.mbnMessage = this.tr('操作失败') + (error.message ? ' · ' + error.message : '');
          }
        },

        async lockSelectedBands() {
          return this.lockSelectedBandsForMode(this.currentNetworkMode || 'LTE');
        },

        async resetBandLocking() {
          if (this.savingNetwork) return;
          this.savingNetwork = true;
          try {
          const result = await SimpleAdmin.Api.networkData({ action: 'reset_bands', lte: this.lte_bands, nsa: this.nsa_bands, sa: this.sa_bands });
          if (!result || result.ok === false) throw new Error(result?.error || result?.response || this.tr('保存失败'));
          this.locked_lte_bands = null;
          this.locked_nsa_bands = null;
          this.locked_sa_bands = null;
          await this.startModalCountdown(3);
          await Promise.all([
            this.getSupportedBands(true, 'ALL'),
            this.getCurrentSettings()
          ]);
          } catch (error) { alert(error.message); }
          finally { this.savingNetwork = false; }
        },

        async saveChanges() {
          if (!this.networkReady || this.savingNetwork) return;
          const newApn = this.newApn;
          const prefNetworkMode = this.prefNetworkMode;

          const payload = { action: 'save_settings' };
          if (this.newPdpType !== null || newApn !== null) {
            payload.pdpType = this.newPdpType || this.pdpType;
            if (!payload.pdpType || payload.pdpType === '-') { alert(this.tr('读取失败')); return; }
            payload.apn = (newApn !== null && newApn !== '') ? newApn : (this.apn !== '-' ? this.apn : '');
          }
          if (this.nrModeControlNew !== null && this.nrModeControlNew !== this.nrModeControlCurrent) {
            payload.nrDisableMode = this.nrModeControlNew;
          }
          if (prefNetworkMode !== null) {
            payload.modePref = prefNetworkMode;
          }
          if (!payload.apn && !payload.pdpType && !payload.modePref && payload.nrDisableMode === undefined) {
            alert("没有做出更改");
            return;
          }

          this.savingNetwork = true;
          try {
            const result = await SimpleAdmin.Api.networkData(payload);
            if (!result || result.ok === false) throw new Error(result?.error || result?.response || this.tr('保存失败'));
            await this.startModalCountdown(3);
            await this.init();
          } catch (error) { alert(error.message); }
          finally { this.savingNetwork = false; }
        },

        async getModel() {
          if (this.model && this.model !== "-") return this.model;
          if (this._modelFetchInFlight) return this._modelFetchInFlight;

          this._modelFetchInFlight = (async () => {
            let lastData = null;
            for (let attempt = 0; attempt < 4; attempt += 1) {
              const data = await SimpleAdmin.Api.networkData({ action: 'model', force: '1' });
              lastData = data;
              if (data.model && data.model !== '-') {
                this.model = data.model;
                break;
              }
              if (!data.pending && attempt >= 1) break;
              await this.sleep(700);
            }
            if (!this.model || this.model === '-') {
              console.warn("[CGMM] 未解析到有效型号，保留现有 model：", this.model, lastData || {});
            }
            this._modelFetchInFlight = null;
            return this.model;
          })();

          return this._modelFetchInFlight;
        },

        getLteCellCount() {
          if (this.cellNum === null || this.cellNum === undefined || this.cellNum === '') return 0;
          const count = Math.floor(Number(this.cellNum));
          if (!Number.isFinite(count) || count < 1) return 0;
          return Math.min(count, 10);
        },

        hasLteManualCellCount() {
          return this.networkModeCell === "LTE" && this.getLteCellCount() > 0;
        },

        visibleLteCellIndexes() {
          const count = this.getLteCellCount();
          const indexes = [];
          for (let i = 1; i <= count; i += 1) indexes.push(i);
          return indexes;
        },

        getLteManualValue(index, field) {
          const suffix = field === 'pci' ? 'pci' : 'earfcn';
          return this[`${suffix}${index}`] || '';
        },

        setLteManualValue(index, field, value) {
          const suffix = field === 'pci' ? 'pci' : 'earfcn';
          this[`${suffix}${index}`] = value;
        },

        clearLteManualInputsAfter(count) {
          for (let i = count + 1; i <= 10; i += 1) {
            this[`earfcn${i}`] = null;
            this[`pci${i}`] = null;
          }
        },

        resetLteManualInputs() {
          this.cellNum = null;
          this.clearLteManualInputsAfter(0);
        },

        normalizeLteCellCount() {
          if (this.cellNum === null || this.cellNum === undefined || this.cellNum === '') {
            this.cellNum = null;
            this.clearLteManualInputsAfter(0);
            return;
          }

          const count = this.getLteCellCount();
          if (count < 1) {
            this.cellNum = null;
            this.clearLteManualInputsAfter(0);
            return;
          }

          this.cellNum = count;
          this.clearLteManualInputsAfter(count);
        },

        onNetworkModeCellChange(event) {
          const selectedMode = event && event.target ? event.target.value : this.networkModeCell;
          this.networkModeCell = selectedMode;
          if (selectedMode === "LTE") {
            this.resetLteManualInputs();
          }
        },

        getVisibleLteManualPairs(count) {
          const pairs = [];
          for (let i = 1; i <= count; i += 1) {
            const earfcn = String(this[`earfcn${i}`] || '').trim();
            const pci = String(this[`pci${i}`] || '').trim();
            if (!earfcn || !pci) return null;
            pairs.push({ earfcn, pci });
          }
          return pairs;
        },

        async cellLockEnableLTE() {
          const cellNum = this.getLteCellCount();
          if (cellNum < 1) {
            alert("请输入要锁定的小区数量");
            return;
          }

          const pairs = this.getVisibleLteManualPairs(cellNum);
          if (!pairs) {
            alert(`请完整填写 ${cellNum} 组 EARFCN 和 PCI`);
            return;
          }

          await this.requestCellLock({
            action: 'lock_lte_manual',
            cellNum,
            pairs: pairs.map(p => `${p.earfcn},${p.pci}`).join(';')
          });
          await this.startModalCountdown(3);
          //await this.getCurrentSettings();
          await this.init();
        },

        async cellLockEnableNR() {
          const { earfcn1: earfcn, pci1: pci, scs, band } = this;
          if (earfcn === null || pci === null || scs === null || band === null) {
            alert("请输入所有必填字段");
            return;
          }
          await this.requestCellLock({ action: 'lock_nr_manual', pci, earfcn, scs, band });
          await this.startModalCountdown(3);
          //await this.getCurrentSettings();
          await this.init();
        },

        async cellLockDisableLTE() {
          await this.requestCellLock({ action: 'unlock_lte' });
          await this.startModalCountdown(3);
          //await this.getCurrentSettings();
          await this.init();
        },

        async cellLockDisableNR() {
          await this.requestCellLock({ action: 'unlock_nr' });
          await this.startModalCountdown(3);
          //await this.getCurrentSettings();
          await this.init();
        },
      };
    }

    function addCheckboxListeners(cellLock) {
      document.querySelectorAll('input.checkbox-band').forEach(function (checkbox) {
        checkbox.onchange = function () {
          const mode = checkbox.dataset.bandMode;
          cellLock.trackCheckboxChanges(mode);
          updateButtonText(mode);
        };
      });
    }

    // 更新每个模式的全选 / 取消选中按钮文本
    function updateButtonText(mode = null) {
      const modes = mode ? [mode] : ['LTE', 'NSA', 'SA'];
      modes.forEach((currentMode) => {
        const checkboxes = document.querySelectorAll(`input.checkbox-band[data-band-mode="${currentMode}"]`);
        const button = document.getElementById(`toggleBands${currentMode}`);
        if (!button) return;
        if (checkboxes.length === 0) {
          button.textContent = "全部选中";
          return;
        }
        let allChecked = true;
        checkboxes.forEach(cb => { if (!cb.checked) allChecked = false; });
        button.textContent = allChecked ? "取消选中" : "全部选中";
      });
    }

if (window.SimpleAdminSpaMode) {
  (window.SimpleAdmin.Pages = window.SimpleAdmin.Pages || {}).network = cellLocking;
} else {
  mountSimpleAdminVueApp(cellLocking);
}
