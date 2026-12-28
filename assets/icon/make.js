// Draws the two SVG files at every size with Edge, and packs them into `assets/app.ico`.
// Only needed after changing one of them: `node assets/icon/make.js`.
const fs=require('fs'),cp=require('child_process'),path=require('path'),os=require('os');
const dir=__dirname, temp=fs.mkdtempSync(path.join(os.tmpdir(),'icon-')), edge='C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const sizes=[16,20,24,32,40,48,64,128,256];
const uri=f=>'data:image/svg+xml;base64,'+fs.readFileSync(path.join(dir,f)).toString('base64');
const html=`<body style="margin:0"><pre id=o></pre><script>
const src={s:"${uri('small.svg')}",l:"${uri('large.svg')}"},sizes=${JSON.stringify(sizes)};
const load=u=>new Promise(k=>{const i=new Image();i.onload=()=>k(i);i.src=u});
(async()=>{const s=await load(src.s),l=await load(src.l),out={};
for(const n of sizes){const c=document.createElement('canvas');c.width=c.height=n;const g=c.getContext('2d');g.imageSmoothingQuality='high';g.drawImage(n<=32?s:l,0,0,n,n);
const d=g.getImageData(0,0,n,n).data;let b='';for(const x of d)b+=String.fromCharCode(x);out[n]={raw:btoa(b),png:c.toDataURL('image/png')}}
document.getElementById('o').textContent='BEGIN'+JSON.stringify(out)+'END'})()</script>`;
fs.writeFileSync(path.join(temp,'page.html'),html);
const r=cp.spawnSync(edge,['--headless=new','--disable-gpu','--no-first-run','--user-data-dir='+path.join(temp,'edge'),'--virtual-time-budget=8000','--dump-dom','file:///'+path.join(temp,'page.html').replace(/\\/g,'/')],{maxBuffer:1<<28,timeout:60000});
const m=r.stdout.toString().match(/BEGIN(\{.*\})END/s);if(!m){console.log('no picture',r.stderr.toString().slice(0,400));process.exit(1)}
const pics=JSON.parse(m[1]);
const entries=sizes.map(n=>{const p=pics[n],png=Buffer.from(p.png.split(',')[1],'base64');
 if(n>=128)return{n,data:png};
 // Plain pixels for the small ones, which every program can read: from the bottom up, blue first, then a mask.
 const raw=Buffer.from(p.raw,'base64'),h=Buffer.alloc(40);h.writeUInt32LE(40,0);h.writeInt32LE(n,4);h.writeInt32LE(n*2,8);h.writeUInt16LE(1,12);h.writeUInt16LE(32,14);
 const px=Buffer.alloc(n*n*4),stride=Math.ceil(n/32)*4,mask=Buffer.alloc(stride*n);
 for(let y=0;y<n;y++)for(let x=0;x<n;x++){const a=(y*n+x)*4,b=((n-1-y)*n+x)*4;px[b]=raw[a+2];px[b+1]=raw[a+1];px[b+2]=raw[a];px[b+3]=raw[a+3];if(raw[a+3]===0)mask[(n-1-y)*stride+(x>>3)]|=128>>(x&7)}
 return{n,data:Buffer.concat([h,px,mask])}});
const head=Buffer.alloc(6);head.writeUInt16LE(1,2);head.writeUInt16LE(entries.length,4);let at=6+16*entries.length;
const dirs=entries.map(e=>{const d=Buffer.alloc(16);d[0]=d[1]=e.n===256?0:e.n;d.writeUInt16LE(1,4);d.writeUInt16LE(32,6);d.writeUInt32LE(e.data.length,8);d.writeUInt32LE(at,12);at+=e.data.length;return d});
fs.writeFileSync(path.join(dir,'..','app.ico'),Buffer.concat([head,...dirs,...entries.map(e=>e.data)]));
console.log('app.ico',fs.statSync(path.join(dir,'..','app.ico')).size,'bytes');
fs.rmSync(temp,{recursive:true,force:true,maxRetries:5,retryDelay:300});
