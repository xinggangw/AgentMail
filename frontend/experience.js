/* Local reading/display preferences. No message content or credentials are persisted. */
var readingPrefs = {size:15, plain:false, compact:false};
try {
  var savedReading = JSON.parse(localStorage.getItem('agentmail-reading') || '{}');
  if(Number.isFinite(savedReading.size)) readingPrefs.size = Math.max(12,Math.min(20,savedReading.size));
  readingPrefs.plain = savedReading.plain === true;
  readingPrefs.compact = savedReading.compact === true;
} catch(e) {}

function applyReadingPrefs(){
  document.body.classList.toggle('compact-list',readingPrefs.compact);
  document.documentElement.style.setProperty('--reader-scale',readingPrefs.size/15);
  $('readerFontSize').textContent = readingPrefs.size;
  $('readerFontDown').disabled = readingPrefs.size <= 12;
  $('readerFontUp').disabled = readingPrefs.size >= 20;
  $('readerPlain').classList.toggle('on',readingPrefs.plain);
  $('readerPlain').setAttribute('aria-pressed',String(readingPrefs.plain));
  $('densityBtn').setAttribute('aria-pressed',String(readingPrefs.compact));
  $('densityBtn').title = t(readingPrefs.compact ? 'display.comfortable' : 'display.compact');
  document.querySelectorAll('#densitySeg button').forEach(function(b){
    b.classList.toggle('on',(b.dataset.density==='compact')===readingPrefs.compact);
    b.setAttribute('aria-pressed',String(b.classList.contains('on')));
  });
}
function saveReadingPrefs(){
  try {localStorage.setItem('agentmail-reading',JSON.stringify(readingPrefs));} catch(e) {}
  applyReadingPrefs();
}
function updateReaderEnvelope(full){
  $('readingControls').hidden = false;
  $('rDetailsToggle').hidden = false;
  $('rRecipients').textContent = t('reader.to_label') + (full.to || '—');
  $('rRecipients').title = full.to || '';
  var fields = [[t('reader.from_label'),(full.from_name || '')+' <'+(full.from_email || '')+'>'],
    [t('compose.to'),full.to || '—'],[t('compose.cc'),full.cc || '—'],
    [t('reader.date_label'),fmtFull(full.date_unix)]];
  $('rDetails').innerHTML = fields.map(function(f){
    return '<dt>'+esc(f[0])+'</dt><dd>'+esc(f[1])+'</dd>';
  }).join('');
}
function resetReaderExtras(){
  $('readingControls').hidden = true;
  $('rDetailsToggle').hidden = true;
  $('rDetails').hidden = true;
  $('rDetailsToggle').setAttribute('aria-expanded','false');
  $('rRecipients').textContent = '';
}
function redrawReaderBody(){
  var reply = $("qBody").value;
  if(app.threadOpen) renderThreadReader();
  else if(app.current && !app.outboxMode && !app.approvalMode) renderFullMessage(app.current);
  $("qBody").value = reply; qAutoGrow();
}
function updateListSummary(){
  var n = app.approvalMode ? app.approvals.length : app.outboxMode ? app.outboxEntries.length
    : app.searchMode ? searchView().length : app.viewMode==='thread' ? filteredThreads().length : filteredMessages().length;
  $('historyBtn').hidden = !app.folder || app.outboxMode || app.approvalMode;
  if(app.searchMode){
    $('listSummary').textContent = t('search.local_count',{n:n});
    return;
  }
  $('listSummary').textContent = t(!app.outboxMode && !app.approvalMode && !app.searchMode && app.viewMode==='thread' ? 'display.threads' : 'display.messages',{n:n});
}
function updateSearchClear(){
  $('searchClear').hidden = !$('searchInput').value && !filtersActive();
}
function resetSearchControls(){
  ++searchRequest;
  if(searchTimer){clearTimeout(searchTimer);searchTimer=null;}
  $('searchInput').value='';app.query='';app.searchFilter.query='';
  clearFilters();updateSearchClear();
  $('filterBar').style.display='none';
  $('filterToggle').setAttribute('aria-expanded','false');
}
function clearMailSearch(){
  ++searchRequest;
  if(searchTimer){clearTimeout(searchTimer);searchTimer=null;}
  $('searchInput').value = '';
  app.query = '';
  app.searchFilter.query = '';
  exitSearchMode();
  clearFilters();
  renderList();renderStatus();updateSearchClear();
  if(app.folder && !app.outboxMode && !app.approvalMode) loadMessages(false);
  $('searchInput').focus();
}
var loginHostsEdited = false;
function isKnownMailDomain(email){
  var domain = email.trim().toLowerCase().split('@').pop();
  return !!MAIL_PROVIDER_PRESETS[domain] || domain === 'hust.edu.cn' || domain.endsWith('.hust.edu.cn');
}
/* 常见邮箱的 IMAP/SMTP 预置：按域名自动填充服务器（用户手改过后不再覆盖）。
   hint 是需要授权码/应用专用密码时的提示 i18n key。 */
var MAIL_PROVIDER_PRESETS = {
  'qq.com':        {imap:'imap.qq.com',   smtp:'smtp.qq.com',   hint:'login.qq_hint'},
  'foxmail.com':   {imap:'imap.qq.com',   smtp:'smtp.qq.com',   hint:'login.qq_hint'},
  '163.com':       {imap:'imap.163.com',  smtp:'smtp.163.com',  hint:'login.163_hint'},
  '126.com':       {imap:'imap.126.com',  smtp:'smtp.126.com',  hint:'login.163_hint'},
  'yeah.net':      {imap:'imap.yeah.net', smtp:'smtp.yeah.net', hint:'login.163_hint'},
  'gmail.com':     {imap:'imap.gmail.com', smtp:'smtp.gmail.com', hint:'login.gmail_hint'},
  'googlemail.com':{imap:'imap.gmail.com', smtp:'smtp.gmail.com', hint:'login.gmail_hint'}
};
function updateLoginProvider(){
  var domain = $('lEmail').value.trim().toLowerCase().split('@').pop();
  var p = MAIL_PROVIDER_PRESETS[domain] || null;
  $('loginAuthHint').hidden = !p;
  if(!p) return;
  $('loginAuthHint').dataset.i18n = p.hint;
  $('loginAuthHint').textContent = t(p.hint);
  if(!loginHostsEdited){
    $('lImapHost').value = p.imap; $('lImapPort').value = '993';
    $('lSmtpHost').value = p.smtp; $('lSmtpPort').value = '465';
  }
}
function plainMessageText(message){
  if(message.body_text) return message.body_text;
  var fragment = document.createElement('template');
  fragment.innerHTML = sanitizeHtml(message.body_html, false);
  fragment.content.querySelectorAll('br').forEach(function(br){br.replaceWith(document.createTextNode('\n'));});
  fragment.content.querySelectorAll('p,div,tr,li,blockquote').forEach(function(el){el.appendChild(document.createTextNode('\n'));});
  return fragment.content.textContent.trim() || t('reader.no_body');
}
function initExperience(){
  $('lEmail').addEventListener('input',updateLoginProvider);
  ['lImapHost','lImapPort','lSmtpHost','lSmtpPort'].forEach(function(id){
    $(id).addEventListener('input',function(){loginHostsEdited=true;});
  });
  $('readerFontDown').addEventListener('click',function(){readingPrefs.size=Math.max(12,readingPrefs.size-1);saveReadingPrefs();});
  $('readerFontUp').addEventListener('click',function(){readingPrefs.size=Math.min(20,readingPrefs.size+1);saveReadingPrefs();});
  $('readerFontSize').addEventListener('click',function(){readingPrefs.size=15;saveReadingPrefs();});
  $('readerPlain').addEventListener('click',function(){
    readingPrefs.plain=!readingPrefs.plain;saveReadingPrefs();redrawReaderBody();
  });
  $('rDetailsToggle').addEventListener('click',function(){
    $('rDetails').hidden=!$('rDetails').hidden;
    this.setAttribute('aria-expanded',String(!$('rDetails').hidden));
  });
  $('densityBtn').addEventListener('click',function(){readingPrefs.compact=!readingPrefs.compact;saveReadingPrefs();});
  $('densitySeg').addEventListener('click',function(e){
    var b=e.target.closest('[data-density]');if(!b)return;
    readingPrefs.compact=b.dataset.density==='compact';saveReadingPrefs();
  });
  $('searchClear').addEventListener('click',clearMailSearch);
  applyReadingPrefs();
}
