/* Shared mockup code: sample data, icons, window shell, review frame, and the Start and Results screens
   (Export and Messages draw dialogs on top of them). Everything here is invented sample data held in memory.
   Nothing reads the real file system or the network. */
const esc=s=>String(s).replace(/[&<>"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
const $=(s,r=document)=>r.querySelector(s), $$=(s,r=document)=>[...r.querySelectorAll(s)];
const KB=1024,MB=KB*1024,GB=MB*1024,TB=GB*1024;
const nf=n=>n.toLocaleString('en-US');
function size(b,approx){
  if(b==null)return '–';
  const [u,d]=b>=TB?['TB',2]:b>=GB?['GB',2]:b>=MB?['MB',1]:b>=KB?['KB',0]:['B',0];
  const v=b/({TB,GB,MB,KB,B:1}[u]);
  return approx?`~${v.toFixed(u==='B'||u==='KB'?0:1)} ${u}`:`${v.toFixed(d)} ${u}`;
}

/* Original 16px line icons */
const P={
 folder:'M1.5 4.5v8h13v-7H8L6.5 3.5h-5z',
 file:'M3.5 1.5h6l3 3v10h-9z M9.5 1.5v3h3',
 link:'M2.5 13.5v-5h8 M7.5 5.5l3 3-3 3 M13.5 2.5v11',
 cloud:'M4.5 12.5a3 3 0 0 1 0-6 4 4 0 0 1 7.5 1 2.5 2.5 0 0 1 0 5z',
 lock:'M3.5 7.5h9v6h-9z M5.5 7.5v-2a2.5 2.5 0 0 1 5 0v2',
 shield:'M8 1.5l5.5 2v4c0 3.5-2.5 5.5-5.5 7-3-1.500-5.500-3.500-5.500-7v-4z',
 search:'M11 7A4 4 0 1 1 3 7a4 4 0 0 1 8 0z M10 10l4 4',
 warn:'M8 2l6.5 12h-13z M8 6.500v3.500 M8 11.500v1',
 info:'M14 8A6 6 0 1 1 2 8a6 6 0 0 1 12 0z M8 7v4 M8 4.500v1',
 ok:'M3 8.500l3.500 3.500L13 4.500',
 x:'M4 4l8 8 M12 4l-8 8',
 right:'M6 4l4 4-4 4', down:'M4 6l4 4 4-4', up:'M4 10l4-4 4 4',
 plug:'M5.500 2v3 M10.500 2v3 M3.500 5h9v3a4.500 4.500 0 0 1-9 0z M8 12.500v2'
};
const ic=(n,s=16)=>`<svg width="${s}" height="${s}" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" aria-hidden="true"><path d="${P[n]}"/></svg>`;
/* App mark: a folder whose lower edge is a ruler */
const MARK='<svg width="20" height="20" viewBox="0 0 20 20" aria-hidden="true"><path d="M1 4h6.500l2 2H19v11H1z" fill="#e9a91c"/><path d="M4 17v-5M7 17v-3M10 17v-5M13 17v-3M16 17v-5" stroke="#0c3b49" stroke-width="1.400"/></svg>';

function shell(inner){
  const c=d=>`<span><svg width="10" height="10" fill="none" stroke="currentColor"><path d="${d}"/></svg></span>`;
  return `<div class="win"><div class="titlebar">${MARK}<span class="name">Folder Lookup</span><div class="winctl" aria-hidden="true">${c('M0 5.5h10')}${c('M.5.5h9v9h-9z')}${c('M0 0l10 10M10 0L0 10')}</div></div><div class="screen">${inner}</div></div>`;
}
const banner=(kind,icon,html,btns='')=>`<div class="banner ${kind}" role="status">${ic(icon)}<p>${html}</p>${btns}</div>`;
const ruler=(pct,soft)=>`<div class="ruler ${soft?'soft':''}"><i style="width:${Math.min(100,pct)}%"></i><b style="left:25%"></b><b style="left:50%"></b><b style="left:75%"></b></div>`;
function dialog(root,{title,body,foot}){
  $('.screen',root).inert=true;
  $('.win',root).insertAdjacentHTML('beforeend',`<div class="scrim"><div class="dlg" role="dialog" aria-modal="true" aria-label="${esc(title)}"><div class="in"><h2 class="h-screen">${title}</h2>${body}</div><div class="ft">${foot}</div></div></div>`);
}

/* ---------- Screens, states and the criteria they cover ---------- */
const SCREENS=[
 {file:'01-start.html',task:'D2',name:'Start',states:[
  ['ready','Ready to scan','1.1, 1.2, 4.1, 4.3b, 4.6, 12.1','First view. The last path and scan mode come back from the previous run. Click drives to add or remove them.'],
  ['queue','Several items queued','1.2, 1.4, 4.1, 4.5','Scans run in the order shown. The number on a card is its place in that order.'],
  ['empty','Nothing selected','1.1, 1.2','The start button stays off until something is in the list.'],
  ['bad-path','Path not found','1.3','The message sits under the path box and nothing is added.'],
  ['no-read','Path cannot be read','1.3','Same place as the missing path message, different reason.'],
  ['windows','Windows folder chosen','5.4','No scan starts. The message appears for the Windows folder and anything inside it.'],
  ['unknown','Drive type unknown','4.1','Windows could not say whether G: is an SSD or a hard disk, so it is scanned like a hard disk.'],
  ['cloud','Cloud folders included','5.5','Files stay online. Only their names and sizes are read.']]},
 {file:'02-progress.html',task:'D3',name:'Progress',states:[
  ['normal','Scanning, normal mode','3.4, 4.3a, 4.3b','The ruler shows how close this scan is to the normal mode limit. Each queued item starts again at zero. It is not a completion bar, because the total is unknown.'],
  ['performance','Scanning, performance mode','3.4','No limit, so no ruler. The moving bar only says that work is going on.'],
  ['queue','Second item in the queue','1.4, 3.4','Finished items keep their result. "Cancel this scan" moves to the next item; "Cancel all" stops the queue.'],
  ['near-limit','200,000 notice','4.3a','Shown once 200,000 items are reached. The scan carries on.'],
  ['memory','2 GB memory warning','3.4','From the memory rules in specs.md. The scan stops by itself at 4 GB and keeps what it found.'],
  ['stopping','Cancelling','3.4, 3.5','Short state between pressing Cancel and the partial result opening.']]},
 {file:'03-results.html',task:'D4',name:'Results',states:[
  ['exact','Exact result','2.5, 5.3, 6.1, 6.2, 6.3, 7.2, 8.1','After a full scan: no badge, no tildes, no banner. Try the arrows, column headings, search and size filter. The real app draws only the visible rows, to keep a million entries smooth.'],
  ['approx','Approximate (quick scan)','2.4','Badge, banner and a tilde before every size. The bars are paler too.'],
  ['approx-limited','Approximate, limited access','2.3, 2.4','The user declined administrator access, or the system has no such prompt. One banner covers both facts: approximate and incomplete.'],
  ['cancelled','Partial: cancelled','3.5','The partial tree stays usable.'],
  ['limit','Partial: normal mode limit','4.3a','Offers a rescan in performance mode.'],
  ['memory','Partial: memory limit','3.5','From the memory rules in specs.md: clean stop at 4 GB.'],
  ['disconnected','Partial: drive disconnected','1.4, 11.1','Each queued drive has its own tab. The alert itself is on the Messages screen.'],
  ['flags','Skipped, no access and links','2.3, 5.1, 5.2, 5.5, 5.6','Every reason is written out in the row, and none of these add to the totals. Select a link to see its target.'],
  ['cloud','Cloud folder included','5.5','Online-only files count as 0 bytes on disk and are labelled.'],
  ['long','Long name and path','6.4','Shortened in the cell, full text in the tooltip and the detail line. This path is over 260 characters.'],
  ['search','Search, sort and filter','7.1, 7.2, 7.3, 7.4, 7.5','While a search or size filter is on, matches show as one flat sorted list, with the Location column telling them apart.'],
  ['filter-error','Size filter error','7.3','The list keeps its last valid filter until the numbers make sense. Typing text shows its own message.'],
  ['no-match','No matches','7.1, 7.3','Nothing fits the search.'],
  ['empty','Empty folder scanned','6.1','The scan worked, but the folder has nothing in it.']]},
 {file:'04-compare.html',task:'D5',name:'Compare',states:[
  ['changes','Two versions compared','10.1, 10.2','Change both versions with the pickers. Amber bars point right for growth, blue bars point left for shrinkage.'],
  ['new','Only new items','10.2','Parent folders stay visible so you can see where the items are.'],
  ['removed','Only removed items','10.2','Items in the older version that are gone from the newer one.'],
  ['same','No differences','10.2','The two versions match.'],
  ['one','Fewer than two versions','10.1','Only complete full scans are saved, as you decided (Q3).']]},
 {file:'05-export.html',task:'D6',name:'Export',states:[
  ['whole','Export the whole scan','9.1, 9.2, 9.5','Opened from Results. Row counts come from the sample behind it.'],
  ['visible','Export what I see','9.1, 9.5','Follows the current search, sort and filter.'],
  ['approx','Export an approximate result','9.1, 9.2','The sizes are still exported, with "yes" in the approximate column.'],
  ['drive-notice','Whole drive scanned: notice','9.5','After a whole-drive scan you may save on that drive, once you have seen this notice (your answer to Q1).'],
  ['refused','Refused: scanned folder','9.5','A scanned folder still refuses the export (your answer to Q1). Export stays off until the location changes.'],
  ['own-folder','The app\'s own folder','9.5, 9.6','The app\'s own settings folder is always allowed, even inside a scanned folder (your answer to Q1).'],
  ['writing','Writing the file','9.1','Only visible on large exports.'],
  ['done','Export finished','9.1, 9.5','"Show in file manager" shows the new file in its folder.'],
  ['error','File could not be written','9.5','The choices are kept, so the user can try again.']]},
 {file:'06-messages.html',task:'D7',name:'Messages',states:[
  ['admin','Administrator explanation','2.1','Windows only. The app\'s own explanation, shown before the Windows prompt. macOS and Linux never ask for this.'],
  ['reopened','Reopened with access','2.2','Windows only. Same start screen, same path, and the scan starts by itself.'],
  ['disconnected','Drive disconnected','11.1, 11.2','Stays on every screen until dismissed, and does not block the next scan.'],
  ['two-disconnected','Two drives disconnected','11.2','Alerts stack, and each one is dismissed separately.'],
  ['missing','Item no longer there','8.3','Shown when "Show in file manager" finds that the path is gone.']]}
];

function setTheme(t){document.documentElement.dataset.theme=t;try{localStorage.flTheme=t}catch{}}
let th=new URLSearchParams(location.search).get('theme');try{th=th||localStorage.flTheme}catch{}
setTheme(th==='dark'?'dark':'light');
const isDark=()=>document.documentElement.dataset.theme==='dark';
const themeBtn=()=>`<button class="th" type="button">Switch to ${isDark()?'light':'dark'} theme</button>`;
function bindTheme(after){$('.th').onclick=()=>{setTheme(isDark()?'light':'dark');after()}}

/* Review frame. render(id, stage) draws one state and may return an interval id. */
function page(file,render){
  const s=SCREENS.find(x=>x.file===file),nx=SCREENS[SCREENS.indexOf(s)+1];
  document.title=`${s.name} - Folder Lookup mockups`;
  let timer;
  const draw=()=>{
    clearInterval(timer);
    const st=s.states.find(x=>x[0]===location.hash.slice(1))||s.states[0];
    document.body.innerHTML=`<div class="rv"><nav aria-label="Mockup states"><a href="index.html">All screens</a><h1>${s.name}</h1>
    <ul class="states">${s.states.map(x=>`<li><a href="#${x[0]}" ${x===st?'aria-current="true"':''}>${esc(x[1])}</a></li>`).join('')}</ul>
    ${nx?`<a href="${nx.file}">Next: ${nx.name}</a><br>`:''}${themeBtn()}</nav>
    <main><div class="about"><p>${esc(st[3])}</p><p class="ac">Covers ${st[2].split(', ').map(a=>'AC-'+a).join(', ')}</p></div><div class="stage"></div></main></div>`;
    bindTheme(draw);
    timer=render(st[0],$('.stage'));
  };
  addEventListener('hashchange',draw);draw();
}

/* ---------- Start screen ---------- */
const DRIVES={
 'C:\\':['System','SSD','NTFS',476*GB,138*GB],'D:\\':['Work','SSD','NTFS',1863*GB,604*GB],'E:\\':['Archive','HDD','NTFS',3726*GB,1210*GB],
 'F:\\':['Travel stick','Removable','exFAT',119*GB,88*GB],'N:\\':['Studio share','Network','SMB',7452*GB,2980*GB],'G:\\':['Docked drive','Unknown','NTFS',931*GB,410*GB]};
const drv=p=>DRIVES[p.slice(0,3).toUpperCase()];
const E_WIN='This is a protected system folder. Folder Lookup never scans it, so no scan was started. Choose another folder.';
const E_READ='You do not have permission to read this folder, so no scan was started.';
const E_GONE='This folder does not exist. Check the spelling, or choose it with the folder picker.';
function startScreen(root,o={}){
  const m={queue:['C:\\'],drives:['C:\\','D:\\','E:\\','F:\\','N:\\'],scan:'full',mode:'normal',cloud:false,path:'',err:'',...o};
  const check=p=>/^c:\\windows(\\|$)/i.test(p)?E_WIN:/^d:\\payroll/i.test(p)?E_READ:!drv(p)||!/^.:\\(Users|Projects|Media|Backup|$)/i.test(p)||/2019/.test(p)?E_GONE:'';
  const cap=b=>b<TB?size(b).replace(/\.\d+/,''):size(b);
  const kind=d=>d[1]==='Unknown'?'Type unknown':d[1];
  const radio=(name,v,t,d)=>`<label class="opt"><input type="radio" name="${name}" value="${v}" ${m[name]===v?'checked':''}><b>${t}</b><span class="sub small">${d}</span></label>`;
  const draw=()=>{
    const odd=m.queue.filter(p=>drv(p)[2]!=='NTFS'), slow=m.queue.map(p=>({HDD:` ${esc(p)} is a hard disk, so it takes longer.`,Unknown:` ${esc(p)} is read like a hard disk, because its type is unknown.`}[drv(p)[1]]||'')).join('');
    const next=m.scan==='quick'?'06-messages.html#admin':'02-progress.html#'+(m.queue.length>1?'queue':m.mode);
    root.innerHTML=shell(`${m.banner||''}<div class="start"><div class="pick"><div><h2 class="h-screen">What do you want to measure?</h2><p class="sub">Folder Lookup only reads. It never changes, moves or opens your files.</p></div>
    <div class="drives">${m.drives.map(p=>{const d=DRIVES[p],q=m.queue.indexOf(p);return `<button class="drive" data-d="${esc(p)}" aria-pressed="${q>=0}"><span class="top"><span class="letter">${p.slice(0,2)}</span><span class="cut">${d[0]}</span><span class="badge ${d[1]==='Unknown'?'note':'plain'}">${kind(d)}</span></span>${ruler((d[3]-d[4])/d[3]*100)}<span class="cap small"><span>${cap(d[4])} free of ${cap(d[3])}</span><span class="sub">${q>=0?`Scan ${q+1}`:d[2]}</span></span></button>`}).join('')}</div>
    <div><label class="h-part" for="path">Or scan one folder</label><form class="pathrow"><input class="field ${m.err?'bad':''}" id="path" placeholder="Paste a path, for example D:\\Projects" value="${esc(m.path)}" ${m.err?'aria-invalid="true" aria-describedby="perr"':''} autocomplete="off" spellcheck="false"><button class="btn">Add</button><button class="btn" type="button" id="browse">${ic('folder')}Choose folder</button></form>
    ${m.err?`<p class="err" id="perr" role="alert" style="margin-top:8px">${ic('warn')}<span>${m.err}</span></p>`:''}</div></div>
    <div class="plan"><div class="body"><section><h3 class="h-part">Scan order</h3>${m.queue.length?`<ol class="queue">${m.queue.map((p,i)=>`<li><span class="n num">${i+1}</span><span class="grow cut" title="${esc(p)}">${esc(p)}</span><span class="small sub">${kind(drv(p))}</span><button class="btn quiet icon" data-rm="${i}" aria-label="Remove ${esc(p)}">${ic('x',14)}</button></li>`).join('')}</ol>`:'<p class="sub" style="margin-top:6px">Nothing here yet. Click a drive or add a folder.</p>'}</section>
    <fieldset><legend class="h-part">Scan type</legend>${radio('scan','quick','Quick',`Approximate sizes in a short time. May ask for more access first.${m.scan==='quick'&&odd.length?` ${esc(odd.join(', '))} is not NTFS, so it gets a full scan.`:''}`)}${radio('scan','full','Full','Exact sizes. No extra access needed.')}</fieldset>
    <fieldset><legend class="h-part">Scan mode</legend>${radio('mode','normal','Normal','Stays in the background while you work. Each full scan stops at 500,000 files and folders.')}${radio('mode','performance','Performance',`As fast as the drive allows, with no file limit.${m.mode==='performance'?slow:''}`)}</fieldset>
    <label class="opt" style="padding:0"><input type="checkbox" id="cloud" ${m.cloud?'checked':''}><b>Include cloud folders</b><span class="sub small">OneDrive and Google Drive. Nothing is downloaded.</span></label></div>
    <div class="foot">${m.queue.length?`<a class="btn main big" href="${next}">Start ${m.scan} scan</a>`:`<button class="btn big" disabled>Start ${m.scan} scan</button>`}</div></div></div>`);
    $$('[data-d]',root).forEach(b=>b.onclick=()=>{const p=b.dataset.d,i=m.queue.indexOf(p);i<0?m.queue.push(p):m.queue.splice(i,1);re(`[data-d="${CSS.escape(p)}"]`)});
    $$('[data-rm]',root).forEach(b=>b.onclick=()=>{m.queue.splice(+b.dataset.rm,1);re('#path')});
    for(const k of ['scan','mode'])$$(`[name=${k}]`,root).forEach(r=>r.onchange=()=>{m[k]=r.value;re(`[value=${r.value}]`)});
    $('#cloud',root).onchange=e=>{m.cloud=e.target.checked};
    const add=p=>{m.err=check(p);m.path=m.err?p:'';if(!m.err&&!m.queue.includes(p))m.queue.push(p);re('#path')};
    $('form',root).onsubmit=e=>{e.preventDefault();const p=$('#path',root).value.trim();if(p)add(p)};
    $('#browse',root).onclick=()=>add('D:\\Projects');
  };
  const re=f=>{draw();$(f,root)?.focus()};
  draw();
}

/* ---------- Sample scan data. Folder sizes and counts are added up from their contents. ---------- */
const F=(name,mb,date,x={})=>({name,size:Math.round(mb*MB),date,...x});
const D=(name,date,kids)=>({name,date,kids});
const A=(name,gb,n,date)=>({name,size:Math.round(gb*GB),items:n,date,dir:1,closed:1}); /* folder whose contents are not in the sample */
const S=(name,flag,date='',x={})=>({name,flag,date,size:null,dir:1,...x});
const LONG='Quarterly report with every appendix, the corrected tables, the reviewer comments and the signed cover letter (final version, do not edit) - Überarbeitung für Zürich.pdf';
const DEEP=['Archive of shared project documents','Northern region and island branches','Correspondence with suppliers and partners','Annual agreements and renewals'];
function treeC({total,k=1,cloud}={}){
  const a=(n,g,c,d)=>A(n,g*k,Math.round(c*k),d);
  const t=D('C:\\','2026-12-19 08:12',[
   D('Users','2026-12-01 09:40',[D('Sample','2026-12-19 13:22',[
     D('Videos','2026-11-30 17:05',[F('Harbour timelapse master.mov',39322,'2026-11-30 17:05'),F('Family trip 2025.mp4',12902,'2025-08-24 20:11'),D('Screen recordings','2026-12-11 15:48',[F('Map renderer demo.mp4',2867,'2026-12-11 15:48'),F('Standup 2026-12-04.mp4',1126,'2026-12-04 10:02'),F('Bug replay.mp4',318,'2026-10-19 16:30')])]),
     a('Pictures',41.7,28412,'2026-12-14 19:26'),
     a('AppData',22.3,214806,'2026-12-19 13:22'),
     D('Downloads','2026-12-18 21:03',[F('linux-desktop-26.04.iso',5939,'2026-12-18 21:03'),F('printer-driver.zip',412,'2026-09-02 11:17'),F('Résumé 東京.docx',0.08,'2026-07-21 08:55')]),
     D('Documents','2026-12-17 14:09',[F('Accounts 2026.xlsx',18.4,'2026-12-17 14:09'),DEEP.reduceRight((kid,n)=>D(n,'2026-06-12 10:31',[kid]),F(LONG,64.2,'2026-06-12 10:31'))]),
     cloud?D('OneDrive','2026-12-19 07:58',[F('Holiday album.zip',0,'2026-08-30 18:20',{flag:'online'}),F('Thesis scans.pdf',0,'2026-03-11 12:45',{flag:'online'}),F('Shopping list.txt',0.004,'2026-12-19 07:58')]):S('OneDrive','cloud','2026-12-19 07:58'),
     S('Private notes','noaccess','2026-05-02 22:10')]),a('Public',0.4,96,'2026-02-10 12:00')]),
   D('Projects','2026-12-19 11:47',[a('map-renderer',18.9,121644,'2026-12-19 11:47'),a('photo-sorter',6.2,48310,'2026-11-02 18:33'),S('assets','link','2026-04-15 09:00',{target:'D:\\Media\\Shared assets'})]),
   a('Program Files',46.8,186220,'2026-12-15 20:14'),a('Program Files (x86)',28.1,94702,'2026-12-09 16:51'),a('ProgramData',12.6,58117,'2026-12-19 08:12'),
   F('pagefile.sys',9728,'2026-12-19 08:12'),F('hiberfil.sys',6554,'2026-12-18 23:58'),
   S('Documents and Settings','link','2025-01-04 10:22',{target:'C:\\Users'}),
   S('Windows','protected','2026-12-16 03:30'),S('$Recycle.Bin','protected','2026-12-01 09:40'),S('System Volume Information','protected','2026-12-19 08:10')]);
  sum(t,'');
  if(total){t.kids.find(n=>n.name==='Program Files (x86)').items+=total-t.items;sum(t,'')}
  return t;
}
function treeN(){const t=D('N:\\Render output','2026-12-19 14:24',[A('Frames',2904.6,15880214,'2026-12-19 14:24'),A('Previews',311.2,2104880,'2026-12-18 19:40'),A('Scene caches',188.4,219457,'2026-12-17 22:06')]);sum(t,'');return t}
function treeE(){const t=D('E:\\','2026-12-02 12:00',[A('Backup 2025',612.4,88140,'2025-12-30 23:10'),A('Raw footage',241.9,3206,'2026-10-08 14:37'),A('Old laptop',96.3,41877,'2024-03-19 19:02'),S('$Recycle.Bin','protected','2026-12-02 12:00')]);sum(t,'');return t}
function treeEmpty(){const t=D('D:\\Projects\\New folder','2026-12-19 14:01',[]);sum(t,'');return t}
function sum(n,parent,up){
  n.up=up;n.parent=parent;n.path=up?(parent.endsWith('\\')?parent:parent+'\\')+n.name:n.name;
  if(n.kids){n.dir=1;n.kids.forEach(c=>sum(c,n.path,n));n.size=n.kids.reduce((s,c)=>s+(c.size||0),0);n.items=n.kids.reduce((s,c)=>s+(c.flag&&c.flag!=='online'?0:1+(c.items||0)),0)}
}
const FLAG={protected:['plain','shield','Skipped: protected'],cloud:['info','cloud','Skipped: cloud'],online:['info','cloud','Online only'],noaccess:['bad-t','lock','No access'],link:['plain','link','Link']};
const tag=f=>f?`<span class="badge ${FLAG[f][0]}">${FLAG[f][2]}</span>`:'';

/* ---------- Results screen ---------- */
function resultsScreen(root,o={}){
  const m={tree:treeC(),approx:false,badge:'',banner:'',meta:'Full scan in performance mode, 19 Dec 2026 14:05, took 47 seconds',open:['C:\\','C:\\Users','C:\\Users\\Sample'],sel:'C:\\Users\\Sample\\Videos',
    q:'',min:'',max:'',minU:'MB',maxU:'GB',sort:'size',dir:-1,tabs:null,tip:false,...o};
  const all=[];(function w(n){all.push(n);(n.kids||[]).forEach(w)})(m.tree);
  const by=p=>all.find(n=>n.path===p), off=n=>n.flag&&n.flag!=='online';
  const open=new Set(m.open), U={B:1,KB,MB,GB};
  let lastRange=[null,null],rows=[];
  const range=()=>{
    const p=v=>v.trim()===''?null:/^\d+([.,]\d+)?$/.test(v.trim())?parseFloat(v.replace(',','.')):NaN;
    const a=p(m.min),b=p(m.max);
    if(Number.isNaN(a)||Number.isNaN(b))return {err:'Enter a number, for example 250 or 1.5.',bad:Number.isNaN(a)?'min':'max'};
    const x=a==null?null:a*U[m.minU],y=b==null?null:b*U[m.maxU];
    if(x!=null&&y!=null&&x>y)return {err:'The minimum is larger than the maximum.',bad:'min'};
    lastRange=[x,y];return {};
  };
  const key=n=>({name:n.name.toLowerCase(),size:n.size??-1,items:n.items??-1,date:n.date}[m.sort]);
  const cmp=(a,b)=>{const x=key(a),y=key(b);return (x<y?-1:x>y?1:0)*m.dir||a.name.localeCompare(b.name)};
  const isFlat=()=>!!m.q.trim()||lastRange.some(x=>x!=null);
  const build=()=>{
    if(isFlat()){const [x,y]=lastRange,q=m.q.trim().toLowerCase();return all.filter(n=>n.up&&n.name.toLowerCase().includes(q)&&(x==null||n.size!=null&&n.size>=x)&&(y==null||n.size!=null&&n.size<=y)).sort(cmp).map(n=>[n,0])}
    const r=[];(function w(n,d){r.push([n,d]);if(open.has(n.path))[...(n.kids||[])].sort(cmp).forEach(c=>w(c,d+1))})(m.tree,0);return r;
  };
  const hl=s=>{const q=m.q.trim(),i=q?s.toLowerCase().indexOf(q.toLowerCase()):-1;return i<0?esc(s):esc(s.slice(0,i))+'<mark>'+esc(s.slice(i,i+q.length))+'</mark>'+esc(s.slice(i+q.length))};
  const head=(k,t,r)=>`<div role="columnheader" ${m.sort===k?`aria-sort="${m.dir>0?'ascending':'descending'}"`:''}><button data-s="${k}" class="${r?'r':''} ${m.sort===k?'on':''}">${t}${m.sort===k?ic(m.dir>0?'up':'down',12):''}</button></div>`;
  const rowHtml=([n,d],flat)=>{
    const pc=n.size==null?null:n.up?(n.up.size?n.size/n.up.size*100:0):100,can=n.dir&&!off(n),op=open.has(n.path);
    return `<div class="gr row ${off(n)?'off':''}" role="row" tabindex="${n.path===m.sel?0:-1}" data-p="${esc(n.path)}" aria-selected="${n.path===m.sel}" ${can?`aria-expanded="${op}"`:''}><div class="nm" role="gridcell" style="padding-left:${d*18}px">${can&&!flat?`<button class="tw" tabindex="-1" aria-label="${op?'Close':'Open'} ${esc(n.name)}">${ic(op?'down':'right',14)}</button>`:'<span class="tw"></span>'}<span class="ic ${can?'':'f'}">${ic(n.flag?FLAG[n.flag][1]:n.dir?'folder':'file')}</span><span class="cut" title="${esc(n.name)}">${hl(n.name)}</span>${tag(n.flag)}</div>
    <div class="r" role="gridcell">${size(n.size,m.approx)}</div><div class="pc" role="gridcell">${pc==null?'<span></span><span class="r">–</span>':ruler(pc,m.approx)+`<span class="r">${pc.toFixed(1)}%</span>`}</div><div class="r" role="gridcell">${n.items!=null?nf(n.items):'–'}</div><div role="gridcell" class="num">${n.date}</div><div class="cut sub" role="gridcell" title="${esc(n.path)}">${esc(n.up?n.parent:n.path)}</div></div>${n.closed&&op&&!flat?`<div class="gr row off"><div class="nm" style="padding-left:${(d+1)*18+27}px"><i>Contents left out of this mockup</i></div></div>`:''}`;
  };
  const list=()=>{
    rows=build();const flat=isFlat(),g=$('.grid',root);
    const hd=`<div class="gr hd" role="row">${head('name','Name')}${head('size','Size',1)}<div class="sub" role="columnheader">Percent of parent</div>${head('items','Items',1)}${head('date','Modified')}<div class="sub" role="columnheader">Location</div></div>`;
    g.innerHTML=all.length<2?`<div class="empty"><h3 class="h-part">This folder is empty</h3><p>The scan finished and found no files or folders in ${esc(m.tree.path)}.</p><a class="btn" href="01-start.html">New scan</a></div>`
      :hd+(rows.length?rows.map(r=>rowHtml(r,flat)).join(''):`<div class="empty"><h3 class="h-part">Nothing matches</h3><p>No file or folder in ${esc(m.tree.path)} fits your search and size filter.</p><button class="btn" id="clear">Clear search and filter</button></div>`);
    $$('[data-s]',g).forEach(b=>b.onclick=()=>{const k=b.dataset.s;if(m.sort===k)m.dir*=-1;else{m.sort=k;m.dir=k==='name'?1:-1}list();$(`[data-s=${k}]`,g).focus()});
    $$('.row[data-p]',g).forEach(r=>{r.onclick=e=>{const n=by(r.dataset.p);if(e.target.closest('button.tw'))toggle(n);pick(n)}});
    const c=$('#clear',g);if(c)c.onclick=()=>{m.q=m.min=m.max='';frame();$('#q',root).focus()};
    side();
  };
  const toggle=n=>{if(!n.dir||off(n))return;open.has(n.path)?open.delete(n.path):open.add(n.path)};
  const pick=n=>{m.sel=n.path;m.tip=false;const g=$('.grid',root),t=g.scrollTop;list();g.scrollTop=t;$('.row[aria-selected=true]',g)?.focus()};
  const side=()=>{
    const n=by(m.sel)||m.tree,ch=[];for(let x=n;x;x=x.up)ch.unshift(x);
    $('.crumbs',root).innerHTML=ch.map((x,i)=>ch.length>6&&i>0&&i<ch.length-3?(i===1?ic('right',12)+`<span class="sub" title="${esc(ch[ch.length-4].path)}">…</span>`:''):`${i?ic('right',12):''}<button class="cut" data-c="${esc(x.path)}" title="${esc(x.path)}">${esc(x.name)}</button>`).join('');
    $$('[data-c]',root).forEach(b=>b.onclick=()=>{const t=by(b.dataset.c);for(let x=t.up;x;x=x.up)open.add(x.path);pick(t)});
    const why={protected:'Protected system folder. It is never scanned, and its size is not counted.',cloud:'Cloud folder, not scanned. Tick "Include cloud folders" on the start screen to scan it.',noaccess:'You do not have permission to read this folder. Its size is not counted.',link:`Link to ${esc(n.target)}. Links are listed but not followed.`,online:'Stored online. It takes 0 bytes on this disk and was not downloaded.'}[n.flag];
    const par=n.parent.length>90?n.parent.slice(0,40)+' … '+n.parent.slice(-44):n.parent;
    $('.detail',root).innerHTML=`<div class="grow"><p class="path"><b>${esc(n.path)}</b></p><p class="sub small">${n.up?`Parent folder: ${esc(par)}`:'Start of this scan'}. ${why||`Size ${size(n.size,m.approx)}, on disk ${size(Math.ceil(n.size/4096)*4096,m.approx)}`}</p></div><a class="btn" href="06-messages.html#missing" title="Shows this item in the file manager. In this mockup it leads to the message for a missing item.">${ic('folder')}Show in file manager</a>`;
    if(m.tip){const g=$('.grid',root),r=$('.row[aria-selected=true]',g);g.insertAdjacentHTML('beforeend',`<div class="tip" role="tooltip" style="left:150px;top:${r.offsetTop+32}px">${esc(n.path)}</div>`);g.scrollTop=r.offsetTop-150}
  };
  const filt=()=>{const r=range(),e=$('.range-err',root);for(const k of ['min','max'])$('#'+k,root).classList.toggle('bad',r.bad===k);e.innerHTML=r.err?`${ic('warn')}<span>${r.err}</span>`:'';e.hidden=!r.err;list()};
  const frame=()=>{
    const unit=id=>`<select class="field" id="${id}" aria-label="Unit">${Object.keys(U).map(u=>`<option ${u===m[id]?'selected':''}>${u}</option>`).join('')}</select>`;
    root.innerHTML=shell(`${m.tabs?`<div class="tabs" role="tablist">${m.tabs.map((t,i)=>`<button role="tab" aria-selected="${!i}">${t}</button>`).join('')}</div>`:''}${m.banner}
    <div class="head"><div class="grow"><div class="line"><h2 class="h-screen cut">${esc(m.tree.path)}</h2>${m.badge}</div><p class="sub">${m.meta}</p></div><div><div class="total">${size(m.tree.size,m.approx)}</div><p class="sub small" style="text-align:right">${nf(m.tree.items)} items</p></div></div>
    <div class="tools"><div class="search">${ic('search')}<input class="field" id="q" placeholder="Search by name" aria-label="Search by name" value="${esc(m.q)}" spellcheck="false"></div>
     <div><div class="range"><label for="min">Size from</label><input class="field" id="min" value="${esc(m.min)}" inputmode="decimal">${unit('minU')}<label for="max">to</label><input class="field" id="max" value="${esc(m.max)}" inputmode="decimal">${unit('maxU')}</div><p class="err small range-err" role="alert" hidden></p></div>
     <div class="acts"><a class="btn" href="01-start.html">New scan</a><a class="btn" href="02-progress.html#performance">Rescan</a><a class="btn" href="04-compare.html">Compare</a><a class="btn" href="05-export.html">Export CSV</a></div></div>
    <div class="crumbs" aria-label="Location of the selected item"></div><div class="grid res" role="treegrid" aria-label="Scan results"></div><div class="detail"></div>`);
    $('#q',root).oninput=e=>{m.q=e.target.value;list()};
    for(const id of ['min','max'])$('#'+id,root).oninput=e=>{m[id]=e.target.value;filt()};
    for(const id of ['minU','maxU'])$('#'+id,root).onchange=e=>{m[id]=e.target.value;filt()};
    $('.grid',root).onkeydown=e=>{
      const i=rows.findIndex(r=>r[0].path===m.sel),n=rows[i]?.[0];if(!n||!e.target.closest('.row'))return;
      const go=x=>{if(x){e.preventDefault();pick(x)}};
      if(e.key==='ArrowDown')go(rows[i+1]?.[0]);else if(e.key==='ArrowUp')go(rows[i-1]?.[0]);
      else if(isFlat())return;
      else if(e.key==='ArrowRight'&&!open.has(n.path)){toggle(n);go(n)}
      else if(e.key==='ArrowLeft'){if(open.has(n.path)){toggle(n);go(n)}else go(n.up)}
    };
    filt();
  };
  frame();
  return {rows:rows.length,total:m.tree.items};
}
const APPROX={approx:true,badge:'<span class="badge note">Quick scan - approximate</span>',meta:'Quick scan, 19 Dec 2026 14:02, took 6 seconds'};
