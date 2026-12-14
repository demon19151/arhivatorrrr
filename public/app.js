(() => {
  const $ = id => document.getElementById(id);
  const fileInput = $('fileInput');
  const dropZone = $('dropZone');
  const fileList = $('fileList');
  const states = ['idleState','readyState','processingState','successState','errorState'].map($);
  const MAX_FILES = 128;
  const MAX_INPUT = 100 * 1024 * 1024;
  const MAX_ARCHIVE = MAX_INPUT + 4 * 1024 * 1024;
  let mode = 'compress', files = [], result = null, busy = false, url = '';

  const tr = (ru,en) => document.documentElement.lang === 'en' ? en : ru;
  const size = n => { if (!n) return tr('0 Б','0 B'); const units=tr('Б,КБ,МБ,ГБ','B,KB,MB,GB').split(',');let i=Math.min(3,Math.floor(Math.log(n)/Math.log(1024)));return `${(n/1024**i).toFixed(i?1:0)} ${units[i]}` };
  const count = n => document.documentElement.lang==='en'?`${n} ${n===1?'file':'files'}`:`${n} ${n%100>=11&&n%100<=14?'файлов':n%10===1?'файл':n%10>=2&&n%10<=4?'файла':'файлов'}`;
  const show = name => states.forEach(s=>s.hidden=s.id!==name);

  function render(){
    $('emptyState').hidden=files.length>0;
    $('fileSection').hidden=files.length===0;
    const total=files.reduce((a,x)=>a+x.file.size,0);
    $('fileCount').textContent=count(files.length);$('totalSize').textContent=size(total);
    $('readyFileCount').textContent=count(files.filter(x=>x.selected).length);
    $('readyTotalSize').textContent=size(files.filter(x=>x.selected).reduce((a,x)=>a+x.file.size,0));
    $('fileList').replaceChildren();
    files.forEach((entry,index)=>{
      const row=document.createElement('div');row.className='file-item';
      const check=document.createElement('input');check.type='checkbox';check.checked=entry.selected;check.disabled=busy;check.setAttribute('aria-label',entry.file.name);check.onchange=()=>{entry.selected=check.checked;render()};
      const info=document.createElement('div');info.className='file-info';
      const name=document.createElement('span');name.className='file-name';name.textContent=entry.file.name;name.title=entry.file.name;
      const bytes=document.createElement('span');bytes.className='file-size';bytes.textContent=size(entry.file.size);info.append(name,bytes);
      const remove=document.createElement('button');remove.className='file-remove';remove.disabled=busy;remove.setAttribute('aria-label',tr('Удалить файл','Remove file'));remove.innerHTML='<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 6 6 18M6 6l12 12"/></svg>';remove.onclick=()=>{files.splice(index,1);render();if(files.length===0)show('idleState')};
      row.append(check,info,remove);fileList.append(row);
    });
    const selected=files.filter(x=>x.selected), totalSelected=selected.reduce((a,x)=>a+x.file.size,0),max=mode==='compress'?MAX_INPUT:MAX_ARCHIVE;
    $('limitMessage').hidden=selected.length===0;
    $('limitMessage').textContent=totalSelected>max?tr(`Превышен лимит ${size(max)}.`,'Combined size limit exceeded.'):mode==='compress'?tr('Максимальный общий размер файлов для сжатия — 100 МиБ.','Maximum combined input size: 100 MiB.'):tr('Максимальный общий размер архивов — 104 МиБ.','Maximum combined archive size: 104 MiB.');
    $('limitMessage').classList.toggle('is-error',totalSelected>max);
    $('startButton').disabled=busy||!selected.length||totalSelected>max;
    $('compressMode').disabled=busy;$('decompressMode').disabled=busy;
    ['selectAllButton','addFilesButton','clearButton'].forEach(id=>$(id).disabled=busy);
    if(files.length){show(result?'successState':'readyState')}
    else show('idleState');
  }

  function add(newFiles){
    const incoming=Array.from(newFiles).filter(f=>mode==='compress'||/\.(sloy|sarb)$/i.test(f.name));
    const room=MAX_FILES-files.length;
    files.push(...incoming.slice(0,room).map(file=>({file,selected:true})));
    if(incoming.length>room) alert(tr(`Можно добавить не больше ${MAX_FILES} файлов.`,`You can add at most ${MAX_FILES} files.`));
    render();
  }
  dropZone.addEventListener('click',e=>{if(!e.target.closest('button'))fileInput.click()});
  dropZone.addEventListener('keydown',e=>{if(e.key==='Enter'||e.key===' '){e.preventDefault();fileInput.click()}});
  fileInput.addEventListener('change',()=>{add(fileInput.files);fileInput.value=''});
  ['dragenter','dragover'].forEach(name=>dropZone.addEventListener(name,e=>{e.preventDefault();dropZone.classList.add('drag-over')}));
  ['dragleave','drop'].forEach(name=>dropZone.addEventListener(name,e=>{e.preventDefault();dropZone.classList.remove('drag-over')}));
  dropZone.addEventListener('drop',e=>add(e.dataTransfer.files));
  $('addFilesButton').onclick=()=>fileInput.click();
  $('selectAllButton').onclick=()=>{const select=files.some(x=>!x.selected);files.forEach(x=>x.selected=select);render()};
  $('clearButton').onclick=()=>{files=[];result=null;render()};

  function setMode(next){
    if(busy)return;
    mode=next;result=null;
    $('modeSwitcher').dataset.mode=mode;
    $('compressMode').classList.toggle('active',mode==='compress');$('decompressMode').classList.toggle('active',mode==='decompress');
    $('compressMode').setAttribute('aria-pressed',String(mode==='compress'));$('decompressMode').setAttribute('aria-pressed',String(mode==='decompress'));
    $('leftTitle').textContent=tr(mode==='compress'?'Сжатие файлов':'Распаковка архива',mode==='compress'?'Compress files':'Extract archives');
    $('leftSubtitle').textContent=tr(mode==='compress'?'Объедините файлы в архив и уменьшите их размер':'Извлеките исходные файлы из архива',mode==='compress'?'Combine files and reduce their size':'Restore original files from an archive');
    $('dropText').textContent=tr(mode==='compress'?'Перетащите файлы сюда':'Перетащите архив сюда',mode==='compress'?'Drop files here':'Drop archives here');
    $('dropHint').textContent=tr('или нажмите для выбора','or click to browse');
    $('formatText').textContent=tr(mode==='compress'?'Поддерживаются любые файлы':'Архивы .sloy и .sarb');
    $('startButtonText').textContent=tr(mode==='compress'?'Сжать файлы':'Распаковать архивы',mode==='compress'?'Compress files':'Extract archives');
    $('downloadButtonText').textContent=tr(mode==='compress'?'Скачать архив':'Скачать файлы');
    fileInput.accept=mode==='compress'?'':'.sloy,.sarb';
    files=[];render();
  }
  $('compressMode').onclick=()=>setMode('compress');$('decompressMode').onclick=()=>setMode('decompress');

  async function api(action,data){
    const res=await fetch('/v1/'+action,{method:'POST',headers:{'Content-Type':'application/octet-stream'},body:data});
    if(!res.ok){let message=tr('Ошибка обработки файла','File processing failed');try{message=(await res.json()).error.message}catch{}throw Error(message)}
    return new Uint8Array(await res.arrayBuffer());
  }
  async function operation(){
    const selected=files.filter(x=>x.selected);if(!selected.length||busy)return;
    busy=true;result=null;render();show('processingState');$('processingText').textContent=tr(mode==='compress'?'Сжатие файлов…':'Распаковка архивов…','Processing files…');
    const start=performance.now();let completed=0;const progress=(n,total)=>{let p=Math.round(100*n/total);$('processingProgressBar').style.width=p+'%';document.querySelector('.progress-track').setAttribute('aria-valuenow',String(p));$('processingProgress').textContent=`${tr('Обработано','Processed')} ${n} ${tr('из','of')} ${total} (${p}%)`};
    let failed=false;
    try{
      if(mode==='compress'){
        const total=selected.reduce((n,x)=>n+x.file.size,0);if(total>MAX_INPUT)throw Error(tr('Общий размер превышает лимит 100 МиБ.','Combined size exceeds 100 MiB.'));
        const entries=[];
        for(const x of selected){const input=new Uint8Array(await x.file.arrayBuffer());entries.push({name:x.file.name,data:await api('compress',input)});progress(++completed,selected.length)}
        const archive=entries.length===1?entries[0].data:makeBundle(entries);
        const originalSize=selected.reduce((n,x)=>n+x.file.size,0);
        result={type:'compress',archive,originalSize,archiveSize:archive.length,elapsed:performance.now()-start,files:entries};
        $('downloadButtonText').textContent=tr('Скачать архив','Download archive');
      }else{
        const total=selected.reduce((n,x)=>n+x.file.size,0);if(total>MAX_ARCHIVE)throw Error(tr('Общий размер архивов превышает лимит 104 МиБ.','Combined archive size exceeds 104 MiB.'));
        const restored=[];let totalRestored=0;
        for(const x of selected){
          const input=await x.file.arrayBuffer();
          const bundle=isBundle(input)?parseBundle(input):null;
          if(bundle?.version===2){for(const entry of bundle.entries){totalRestored+=entry.data.length;if(totalRestored>MAX_INPUT)throw Error(tr('Распакованные файлы превышают лимит 100 МиБ.','Restored files exceed 100 MiB.'));restored.push(entry)}}
          else for(const entry of bundle?.entries||[{name:x.file.name.replace(/\.sloy$/i,''),data:new Uint8Array(input)}]){const data=await api('decompress',entry.data);totalRestored+=data.length;if(totalRestored>MAX_INPUT)throw Error(tr('Распакованные файлы превышают лимит 100 МиБ.','Restored files exceed 100 MiB.'));restored.push({name:entry.name,data})}
          progress(++completed,selected.length);
        }
        result={type:'decompress',files:restored,archiveCount:selected.length,compressedInputSize:total,totalRestored,elapsed:performance.now()-start};
        $('downloadButtonText').textContent=tr('Скачать файлы','Download files');
      }
      renderResult();show('successState');
    }catch(e){failed=true;$('errorMessage').textContent=e.message||String(e)}
    finally{busy=false;render();if(failed)show('errorState')}
  }
  $('startButton').onclick=operation;$('retryButton').onclick=operation;

  function makeBundle(entries,version=1){
    const enc=new TextEncoder();const named=entries.map(e=>({name:enc.encode(e.name),data:e.data}));
    const total=9+named.reduce((n,e)=>n+8+e.name.length+e.data.length,0);if(total>MAX_ARCHIVE)throw Error(tr('Готовый архив превышает лимит 100 МиБ.','Resulting archive exceeds 100 MiB.'));
    const out=new Uint8Array(total),view=new DataView(out.buffer);out.set([83,65,82,66,version]);view.setUint32(5,named.length,true);let p=9;
    for(const e of named){view.setUint32(p,e.name.length,true);p+=4;out.set(e.name,p);p+=e.name.length;view.setUint32(p,e.data.length,true);p+=4;out.set(e.data,p);p+=e.data.length}return out;
  }
  function isBundle(buffer){const b=new Uint8Array(buffer);return b.length>=4&&b[0]===83&&b[1]===65&&b[2]===82&&b[3]===66}
  function parseBundle(buffer){
    const b=new Uint8Array(buffer),v=new DataView(buffer),dec=new TextDecoder();if(b.length<9||![1,2].includes(v.getUint8(4)))throw Error('Некорректный SARB-архив');
    const count=v.getUint32(5,true);if(count>MAX_FILES)throw Error('Слишком много файлов в архиве');let p=9;const entries=[];
    for(let i=0;i<count;i++){if(p+4>b.length)throw Error('Повреждённый список файлов');const nl=v.getUint32(p,true);p+=4;if(nl>b.length-p-4)throw Error('Некорректное имя файла');const name=dec.decode(b.subarray(p,p+nl));p+=nl;const dl=v.getUint32(p,true);p+=4;if(dl>b.length-p)throw Error('Обрезаны данные файла');entries.push({name,data:b.slice(p,p+dl)});p+=dl}
    if(p!==b.length)throw Error('В архиве есть лишние данные');return {version:v.getUint8(4),entries};
  }
  function renderResult(){
    if(!result)return;
    const row=(label,value,highlight=false)=>`<div class="stat-row"><span class="stat-label">${label}</span><span class="stat-value${highlight?' highlight':''}">${value}</span></div>`;
    if(result.type==='compress'){
      const ratio=result.archiveSize?result.originalSize/result.archiveSize:0,saved=Math.max(0,Math.round((1-result.archiveSize/result.originalSize)*100));
      $('resultStats').innerHTML=row(tr('Файлов обработано:','Files processed:'),count(result.files.length))+row(tr('Размер до сжатия:','Original size:'),size(result.originalSize))+row(tr('Размер архива:','Archive size:'),size(result.archiveSize))+row(tr('Экономия:','Saved:'),`${saved}% (${ratio.toFixed(2)}×)`,true)+row(tr('Время обработки:','Processing time:'),`${(result.elapsed/1000).toFixed(2)} ${tr('с','s')}`);
    }else{$('resultStats').innerHTML=row(tr('Архивов распаковано:','Archives extracted:'),result.archiveCount)+row(tr('Файлов восстановлено:','Files restored:'),result.files.length,true)+row(tr('Размер архивов:','Archive size:'),size(result.compressedInputSize))+row(tr('Восстановленный размер:','Restored size:'),size(result.totalRestored))+row(tr('Время обработки:','Processing time:'),`${(result.elapsed/1000).toFixed(2)} ${tr('с','s')}`)}
  }
  $('downloadButton').onclick=()=>{
    if(!result)return;
    if(result.type==='compress')download(result.archive,result.files.length===1?result.files[0].name+'.sloy':'compressed-files.sarb');
    else if(result.files.length===1)download(result.files[0].data,result.files[0].name);
    else download(makeBundle(result.files.map(x=>({name:x.name,data:x.data})),2), 'restored-files.sarb');
  };
  function download(data,name){const link=document.createElement('a');url=URL.createObjectURL(new Blob([data],{type:'application/octet-stream'}));link.href=url;link.download=name;link.click();setTimeout(()=>{URL.revokeObjectURL(url);url=''},1000)}
  $('resetButton').onclick=()=>{result=null;files=[];render()};

  $('themeToggle').onclick=()=>{const next=document.documentElement.dataset.theme==='dark'?'light':'dark';document.documentElement.dataset.theme=next;localStorage.setItem('sloy-theme',next)};
  document.documentElement.dataset.theme=localStorage.getItem('sloy-theme')||'dark';
  $('languageButton').onclick=()=>{
    const en=document.documentElement.lang!=='en';document.documentElement.lang=en?'en':'ru';$('languageButton').firstChild.textContent=en?'EN ':'RU ';
    $('leftTitle').textContent=tr(mode==='compress'?'Сжатие файлов':'Распаковка архива',mode==='compress'?'Compress files':'Extract archives');
    $('leftSubtitle').textContent=tr(mode==='compress'?'Объедините файлы в архив и уменьшите их размер':'Извлеките исходные файлы из архива',mode==='compress'?'Combine files and reduce their size':'Restore original files from an archive');
    $('dropText').textContent=tr(mode==='compress'?'Перетащите файлы сюда':'Перетащите архив сюда',mode==='compress'?'Drop files here':'Drop archives here');
    $('dropHint').textContent=tr('или нажмите для выбора','or click to browse');
    $('formatText').textContent=tr(mode==='compress'?'Поддерживаются любые файлы':'Архивы .sloy и .sarb','Any file type is supported');
    $('compressMode').textContent=tr('Сжатие','Compress');$('decompressMode').textContent=tr('Распаковка','Extract');
    $('selectAllButton').textContent=tr('Выбрать все','Select all');$('addFilesButton').textContent=tr('Добавить ещё','Add more');$('clearButton').textContent=tr('Очистить','Clear');
    $('emptyState').querySelector('p').textContent=tr('Файлы не выбраны','No files selected');$('startButtonText').textContent=tr(mode==='compress'?'Сжать файлы':'Распаковать архивы',mode==='compress'?'Compress files':'Extract archives');
    $('idleState').querySelector('p').textContent=tr('Выберите файлы для начала работы','Select files to get started');
    $('successState').querySelector('.success-indicator strong').textContent=tr('Готово!','Done!');
    $('resetButton').textContent=tr('Обработать другие файлы','Process other files');$('retryButton').textContent=tr('Попробовать снова','Try again');
    $('themeToggle').title=tr('Переключить тему','Toggle theme');$('themeToggle').setAttribute('aria-label',$('themeToggle').title);
    if(result)renderResult();render();
  };
  render();
})();
