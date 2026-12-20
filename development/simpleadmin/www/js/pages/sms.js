function fetchSMS() {
  return {
    smsEnabled: false,
        sending: false, deleting: false, savedSmsSettings: null,
    smsView: 'inbox',
    selectSmsView(view) {
      if (!['inbox','compose'].includes(view)) return;
      this.smsView=view;
      document.querySelector('[data-page="sms"]').dataset.smsView=view;
      this.closeMessageDetail();
      if (view==='inbox') { this.requestSMS(); this.startSMSAutoRefresh(); } else this.stopSMSAutoRefresh();
      window.dispatchEvent(new CustomEvent('simpleadmin:sms-view',{detail:{view}}));
    },
    deleteAfterDay: false,
    smsSettingsLoaded: false,
    smsSettingsLoading: false,
    smsSettingsSaving: false,
    smsSettingsMessage: '',
    pendingDeletes: 0,
    async loadSmsSettings() {
      if (this.smsSettingsLoading || this.smsSettingsSaving) return;
      this.smsSettingsLoading=true;
      try {
        const response=await SimpleAdmin.Api.request('/api/forwarding');const data=await response.json();
        if (!response.ok) throw new Error(data.error || '读取设置失败');
        this.smsEnabled=data.sms_enabled;this.deleteAfterDay=data.delete_after_day;this.pendingDeletes=data.cleanup.pending;
        this.savedSmsSettings = {smsEnabled: this.smsEnabled, deleteAfterDay: this.deleteAfterDay};
        this.smsSettingsLoaded = true;
        this.smsSettingsMessage=data.cleanup.clock_paused ? SimpleAdmin.Lang.t('系统时间异常，自动删除已延后') : (data.cleanup.error || '');
        if (this.smsEnabled) {await this.requestSMS({force:true});this.startSMSAutoRefresh();} else {this.stopSMSAutoRefresh();this.clearData();}
      } catch(error) {this.smsSettingsMessage=error.message;} finally {this.smsSettingsLoading=false;}
    },
    async saveSmsSettings() {
      if (this.smsSettingsSaving || this.smsSettingsLoading) return;
      this.smsSettingsSaving=true;this.smsSettingsMessage='';
      try {
        const response=await SimpleAdmin.Api.request('/api/sms/settings',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({enabled:this.smsEnabled,delete_after_day:this.deleteAfterDay})});const data=await response.json();
        if (!response.ok) throw new Error(data.error || '保存失败');
        this.smsEnabled=data.sms_enabled;this.deleteAfterDay=data.delete_after_day;this.pendingDeletes=data.cleanup.pending;
        this.savedSmsSettings = {smsEnabled: this.smsEnabled, deleteAfterDay: this.deleteAfterDay};
        this.smsSettingsMessage=SimpleAdmin.Lang.t('已保存');
        window.dispatchEvent(new CustomEvent('simpleadmin:sms-settings'));
        if (this.smsEnabled) {await this.requestSMS({force:true});this.startSMSAutoRefresh();} else {this.stopSMSAutoRefresh();this.clearData();}
      } catch(error) {
        if (this.savedSmsSettings) Object.assign(this, this.savedSmsSettings);
        this.smsSettingsMessage = error.message;
      } finally { this.smsSettingsSaving = false; }
    },
    isLoading: false,
    messages: [],
    senders: [],
    dates: [],
    selectedMessages: [],
    phoneNumber: '',
    messageToSend: '',
    messageIndices: [],
    serviceCenters: [],
    activeMessageIndex: null,
    smsDetailGlobalHandlersBound: false,
    smsAutoRefreshTimer: null,
    smsAutoRefreshInFlight: false,
    smsAutoRefreshIntervalMs: 5000,
    smsListSignature: '',
    smsIndexSignature: '',
    smsMetaSignature: '',
    smsPendingData: null,
    smsPendingIndexSignature: '',
    smsPendingListSignature: '',
    smsPendingStableCount: 0,
    smsPendingFirstSeenAt: 0,
    smsStablePollsRequired: 2,
    smsPendingMaxWaitMs: 15000,

    clearData() {
      this.messages = [];
      this.senders = [];
      this.dates = [];
      this.selectedMessages = [];
      this.messageIndices = [];
      this.smsListSignature = '';
      this.smsIndexSignature = '';
      this.smsMetaSignature = '';
      this.resetSMSPendingRefresh();
      this.activeMessageIndex = null;
      this.setMessageDetailOpenState(false);
      this.syncSelectAllCheckbox();
    },

    requestSMS(options = {}) {
      if (!this.smsEnabled) return Promise.resolve();
      const silent = options.silent === true;
      const params = { action: 'list' };
      if (options.force === true) params.force = '1';
      if (!silent) this.isLoading = true;
      return SimpleAdmin.Api.smsData(params)
        .then((data) => {
          this.applySMSData(data, {
            keepDetail: options.keepDetail === true,
            keepSelection: options.keepSelection === true
          });
        })
        .finally(() => {
          if (!silent) this.isLoading = false;
        });
    },

    applySMSData(data, options = {}) {
      if (data.disabled) {this.smsEnabled=false;this.stopSMSAutoRefresh();this.clearData();return;}
      const activeKey = options.keepDetail === true ? this.currentMessageKey(this.activeMessageIndex) : '';
      const selectedKeys = options.keepSelection === true
        ? this.selectedMessages.map((index) => this.currentMessageKey(index)).filter(Boolean)
        : [];

      this.messages = [];
      this.senders = [];
      this.dates = [];
      this.selectedMessages = [];
      this.messageIndices = [];
      this.serviceCenters = data.serviceCenters || [];
      (data.messages || []).forEach((msg) => {
        const date = msg.date ? this.parseCustomDate(String(msg.date).replace(/[+-]\d{2}$/, '')) : new Date(NaN);
        this.pushSMSMessage(
          msg.sender || '',
          Number.isNaN(date.getTime()) ? new Date() : date,
          msg.text || '',
          msg.indices || [],
          Array.isArray(msg.textLines) ? msg.textLines : [],
          msg.storage || 'ME', msg.fingerprint
        );
      });

      this.smsListSignature = this.makeSMSListSignature(data);
      this.smsIndexSignature = this.makeSMSIndexSignature(data);
      this.smsMetaSignature = this.makeSMSMetaSignature(data);
      this.resetSMSPendingRefresh();
      this.restoreSelectionByKeys(selectedKeys);
      this.restoreActiveMessageByKey(activeKey);
      this.syncSelectAllCheckbox();
    },

    pushSMSMessage(sender, date, text, indices, textLines = [], storage = 'ME', fingerprint = '') {
      const normalizedText = this.normalizeMessageText(text);
      const lines = this.normalizeMessageLines(normalizedText, textLines);
      this.messageIndices.push(indices);
      this.senders.push(sender);
      this.dates.push(this.formatDate(date));
      this.messages.push({ text: normalizedText, lines, sender, date, indices, storage, fingerprint });
    },

    normalizeMessageText(text) {
      return String(text || '')
        .replace(/\r\n/g, '\n')
        .replace(/\r/g, '\n')
        .replace(/[\v\f\u0085\u2028\u2029]/g, '\n');
    },

    normalizeMessageLines(text, textLines = []) {
      if (Array.isArray(textLines) && textLines.length > 0) {
        const lines = [];
        textLines.forEach((line) => {
          this.normalizeMessageText(line).split('\n').forEach((part) => {
            lines.push(part);
          });
        });
        return lines;
      }
      return this.normalizeMessageText(text).split('\n');
    },

    getMessagePreview(message) {
      const text = Array.isArray(message?.lines) ? message.lines.join(' ') : message?.text;
      return String(text || '').replace(/\s+/g, ' ').trim() || '（无内容）';
    },

    makeSMSListSignature(data) {
      return JSON.stringify((data.messages || []).map((msg) => [
        msg.storage || 'ME',
        msg.sender || '',
        msg.date || '',
        msg.text || '',
        Array.isArray(msg.indices) ? msg.indices.join(',') : '',
        Array.isArray(msg.textLines) ? msg.textLines.join('\n') : ''
      ]));
    },

    makeSMSIndexSignature(data) {
      const indices = [];
      (data.messages || []).forEach((msg) => {
        if (!Array.isArray(msg.indices)) return;
        msg.indices.forEach((index) => {
          const n = Number(index);
          if (Number.isFinite(n)) indices.push(`${msg.storage || 'ME'}:${n}`);
        });
      });
      indices.sort();
      return indices.join(',');
    },

    hasIncompleteMultipartSMS(data) {
      return (data.messages || []).some((msg) => {
        const total = Number(msg.concatTotal || 0);
        if (!Number.isFinite(total) || total <= 1) return false;
        const indices = Array.isArray(msg.indices) ? msg.indices : [];
        return indices.length < total;
      });
    },

    resetSMSPendingRefresh() {
      this.smsPendingData = null;
      this.smsPendingIndexSignature = '';
      this.smsPendingListSignature = '';
      this.smsPendingStableCount = 0;
      this.smsPendingFirstSeenAt = 0;
    },

    messageKey(message, sender, dateText) {
      if (!message) return '';
      const indices = Array.isArray(message.indices) ? message.indices.join(',') : '';
      return [message.storage || 'ME', indices, message.fingerprint || '', sender || message.sender || '', dateText || '', message.text || ''].join('|');
    },

    currentMessageKey(index) {
      if (index === null || index === undefined) return '';
      return this.messageKey(this.messages[index], this.senders[index], this.dates[index]);
    },

    restoreSelectionByKeys(keys) {
      if (!Array.isArray(keys) || keys.length === 0) return;
      const keySet = new Set(keys);
      this.selectedMessages = this.messages
        .map((_, index) => index)
        .filter((index) => keySet.has(this.currentMessageKey(index)));
    },

    restoreActiveMessageByKey(key) {
      if (!key) {
        this.activeMessageIndex = null;
        this.setMessageDetailOpenState(false);
        return;
      }
      const nextIndex = this.messages.findIndex((_, index) => this.currentMessageKey(index) === key);
      if (nextIndex >= 0) {
        this.activeMessageIndex = nextIndex;
        this.setMessageDetailOpenState(true);
        return;
      }
      this.activeMessageIndex = null;
      this.setMessageDetailOpenState(false);
    },

    syncSelectAllCheckbox() {
      const selectAllCheckbox = document.getElementById('selectAllCheckbox');
      if (!selectAllCheckbox) return;
      const hasMessages = this.messages.length > 0;
      selectAllCheckbox.checked = hasMessages && this.selectedMessages.length === this.messages.length;
    },

    bindMessageDetailGlobalHandlers() {
      if (this.smsDetailGlobalHandlersBound) return;
      this.smsDetailGlobalHandlersBound = true;
      window.addEventListener('simpleadmin:page-changed', (event) => {
        if (event?.detail?.page === 'sms') {
          this.loadSmsSettings();
          return;
        }
        this.stopSMSAutoRefresh();
        this.closeMessageDetail();
      });
      document.addEventListener('visibilitychange', () => {
        if (!document.hidden && this.isSMSPageActive() && this.smsSettingsLoaded) this.autoRefreshSMS();
      });
      window.addEventListener('keydown', (event) => {
        if (event.key === 'Escape' && this.activeMessageIndex !== null) {
          this.closeMessageDetail();
        }
      });
    },

    isSMSPageActive() {
      const page = document.querySelector('.sa-page[data-page="sms"]');
      return !!page && page.classList.contains('active') && this.smsView==='inbox';
    },

    startSMSAutoRefresh() {
      if (!this.smsEnabled || !this.smsSettingsLoaded) return;
      if (!this.isSMSPageActive()) return;
      if (this.smsAutoRefreshTimer) return;
      this.smsAutoRefreshTimer = setInterval(() => {
        this.autoRefreshSMS();
      }, this.smsAutoRefreshIntervalMs);
    },

    stopSMSAutoRefresh() {
      if (this.smsAutoRefreshTimer) {
        clearInterval(this.smsAutoRefreshTimer);
        this.smsAutoRefreshTimer = null;
      }
      this.smsAutoRefreshInFlight = false;
      this.resetSMSPendingRefresh();
    },

    autoRefreshSMS() {
      if (!this.isSMSPageActive() || !this.smsEnabled) {
        this.stopSMSAutoRefresh();
        return;
      }
      if (document.hidden || this.smsAutoRefreshInFlight || this.isLoading) return;
      this.smsAutoRefreshInFlight = true;
      SimpleAdmin.Api.smsData({ action: 'list_meta' })
        .then((data) => {
          if (data.disabled) {this.smsEnabled=false;this.stopSMSAutoRefresh();this.clearData();return null;}
          if (!this.isSMSPageActive()) return null;
          return this.handlePolledSMSMeta(data);
        })
        .catch(() => {
          // Keep the timer alive; the next interval can retry.
        })
        .finally(() => {
          this.smsAutoRefreshInFlight = false;
        });
    },

    makeSMSMetaSignature(data) {
      return JSON.stringify((data.messages || []).map((msg) => [
        msg.fingerprint || '',
        msg.storage || 'ME',
        msg.sender || '',
        msg.date || '',
        Array.isArray(msg.indices) ? msg.indices.join(',') : '',
        msg.concatTotal || '',
        msg.concatRef || '',
        msg.concatSeq || ''
      ]));
    },

    handlePolledSMSMeta(data) {
      const indexSignature = this.makeSMSIndexSignature(data);
      if (indexSignature === this.smsIndexSignature && this.makeSMSMetaSignature(data) === this.smsMetaSignature) {
        this.resetSMSPendingRefresh();
        return null;
      }

      const metaSignature = this.makeSMSMetaSignature(data);
      const now = Date.now();
      if (indexSignature === this.smsPendingIndexSignature && metaSignature === this.smsPendingListSignature) {
        this.smsPendingStableCount += 1;
      } else {
        this.smsPendingData = data;
        this.smsPendingIndexSignature = indexSignature;
        this.smsPendingListSignature = metaSignature;
        this.smsPendingStableCount = 1;
        this.smsPendingFirstSeenAt = now;
      }

      const waited = now - this.smsPendingFirstSeenAt;
      const incompleteMultipart = this.hasIncompleteMultipartSMS(this.smsPendingData || data);
      if (incompleteMultipart && waited < this.smsPendingMaxWaitMs) return null;
      if (this.smsPendingStableCount < this.smsStablePollsRequired && waited < this.smsPendingMaxWaitMs) return null;

      return this.fetchStableSMSList(this.smsPendingIndexSignature, metaSignature);
    },

    fetchStableSMSList(expectedIndexSignature, expectedMeta) {
      return SimpleAdmin.Api.smsData({ action: 'list', force: '1' })
        .then((data) => {
          if (!this.isSMSPageActive()) return;
          const indexSignature = this.makeSMSIndexSignature(data);
          if (indexSignature === this.smsIndexSignature && this.makeSMSMetaSignature(data) === this.smsMetaSignature) {
            this.resetSMSPendingRefresh();
            return;
          }
          if (indexSignature !== expectedIndexSignature || this.makeSMSMetaSignature(data) !== expectedMeta) {
            this.smsPendingData = data;
            this.smsPendingIndexSignature = indexSignature;
            this.smsPendingListSignature = this.makeSMSMetaSignature(data);
            this.smsPendingStableCount = 1;
            this.smsPendingFirstSeenAt = Date.now();
            return;
          }
          this.applySMSData(data, { keepDetail: true, keepSelection: true });
        });
    },

    setMessageDetailOpenState(isOpen) {
      if (document.body) {
        document.body.classList.toggle('sa-sms-detail-open', isOpen);
      }
    },

    openMessageDetail(index) {
      this.activeMessageIndex = index;
      this.setMessageDetailOpenState(true);
      if (typeof this.$nextTick === 'function') {
        this.$nextTick(() => {
          const closeButton = document.querySelector('.sa-sms-detail-modal .btn-close');
          if (closeButton) closeButton.focus({ preventScroll: true });
        });
      }
    },

    closeMessageDetail() {
      this.activeMessageIndex = null;
      this.setMessageDetailOpenState(false);
    },

    parseCustomDate(dateStr) {
      const [datePart, timePart] = String(dateStr || '').split(',');
      if (!datePart || !timePart) return new Date(NaN);
      // Modems report SMS times as yy/MM/dd,hh:mm:ss±zz.
      const [year, month, day] = datePart.split('/').map((part) => parseInt(part, 10));
      const [hour, minute, second] = timePart.split(':').map((part) => parseInt(part, 10));
      return new Date(Date.UTC(2000 + year, month - 1, day, hour, minute, second));
    },

    formatDate(date) {
      const year = date.getUTCFullYear() - 2000;
      const month = (date.getUTCMonth() + 1).toString().padStart(2, '0');
      const day = date.getUTCDate().toString().padStart(2, '0');
      const hour = date.getUTCHours().toString().padStart(2, '0');
      const minute = date.getUTCMinutes().toString().padStart(2, '0');
      const second = date.getUTCSeconds().toString().padStart(2, '0');
      return `${year.toString().padStart(2, '0')}/${month}/${day},${hour}:${minute}:${second}`;
    },

    async deleteSelectedSMS() {
      if (this.deleting) return;
      if (this.selectedMessages.length === 0) {
        console.warn('没有选中的短信');
        return;
      }

      if (!this.messageIndices || this.messageIndices.length === 0) {
        console.error('短信索引未正确初始化或为空');
        return;
      }

      const banks = new Map();
      this.selectedMessages.forEach((index) => {
        const message = this.messages[index];
        const storage = message.storage || 'ME';
        if (!banks.has(storage)) banks.set(storage, []);
        banks.get(storage).push(message);
      });

      if (banks.size === 0) {
        console.warn('没有有效的短信索引');
        return;
      }

      try {
        this.deleting = true;
        for (const [storage, messages] of banks) {
          const result = await SimpleAdmin.Api.smsData({
            action: 'delete_indices', storage,
            indices: messages.flatMap(message => message.indices).join(','),
            fingerprints: messages.map(message => message.fingerprint).join(',')
          });
          if (result?.ok === false) throw new Error(result.error || '删除失败');
        }
      } catch (error) {
        this.showNotification(error.message || '删除失败，正在刷新短信', 'warning');
      } finally {
        try { await this.requestSMS({force:true,keepSelection:true}); }
        catch (error) { this.showNotification(error.message, 'warning'); }
        finally { this.deleting = false; }
      }
    },

    async sendSMS() {
      if (this.sending) return;
      this.sending = true;
      try { await this.sendOnce(); } finally { this.sending = false; }
    },

    async sendOnce() {
      if (!this.phoneNumber || !this.messageToSend) {
        this.showNotification('号码或内容不能为空', 'warning');
        return;
      }

      try {
        const simStatus = await SimpleAdmin.Api.smsData({ action: 'sim_status' });
        if (!simStatus.inserted) {
          this.showNotification('未检测到 SIM 卡', 'danger');
          return;
        }
      } catch (error) { this.showNotification(error.message,'warning'); return; }

          try {
            const result = await SimpleAdmin.Api.smsData({
          action: 'send',
          number: this.phoneNumber,
          message: this.messageToSend
        });
        if (result.ok) {
          this.showNotification('短信发送成功！', 'success');
          return;
        }
        this.showNotification(`短信发送失败：${result.error || '未知错误'}`, 'danger');
      } catch (error) {
        this.showNotification(`短信发送失败：${error?.message || '网络错误'}`, 'danger');
      }
    },

    showNotification(message, type = 'info') {
      const n = document.getElementById('notification');
      const translated = SimpleAdmin.Lang ? SimpleAdmin.Lang.t(message) : message;
      n.innerText = translated;
      n.dataset.simpleadminI18nKey = message;
      n.className = `alert alert-${type}`;
      n.style.display = 'block';
      clearTimeout(this.noticeTimer);
          this.noticeTimer = setTimeout(() => { n.style.display = 'none'; }, 5000);
    },

    init() {
      this.bindMessageDetailGlobalHandlers();
      this.clearData();
      this.loadSmsSettings();
    },

    toggleAll(event) {
      this.selectedMessages = event.target.checked ? this.messages.map((_, index) => index) : [];
      this.syncSelectAllCheckbox();
    }
  };
}

if (window.SimpleAdminSpaMode) {
  (window.SimpleAdmin.Pages = window.SimpleAdmin.Pages || {}).sms = fetchSMS;
} else {
  mountSimpleAdminVueApp(fetchSMS);
}
