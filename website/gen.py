"""Writes the page and the home page section, so both share one preview window."""
import sys
SHA,SIZE,VER=sys.argv[1],sys.argv[2],'0.3.1 beta'
URL='https://downloads.corevisionai.space/windows/APFS-Reader-0.3.1-beta-windows-x64-setup.exe'
SRC='https://github.com/carldizonofficial/apfs-reader'
F='<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M1 5a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2z" fill="#6C8BFF"/></svg>'
D='<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 1h8l5 5v11a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V3a2 2 0 0 1 2-2z" fill="#C5CCDA"/><path d="M12 1l5 5h-5z" fill="#8E9BAF"/></svg>'
rows=[(F,'Family photos','Folder','',''),(F,'Projects','Folder','','ar-pick'),(F,'Old MacBook','Folder','',''),(D,'Budget 2026.xlsx','Spreadsheet','84 KB',''),(D,'Birthday.mov','Video','1.2 GB','')]
WIN=f'''<figure class="ar-shot">
<div class="ar-win" role="img" aria-label="APFS Reader showing the folders on a Mac drive, with buttons to copy files and connect the drive to File Explorer">
<div class="ar-bar"><img src="/home/apfs-reader.svg" alt="" width="20" height="20">APFS Reader</div>
<div class="ar-tools"><span class="ar-drive">Backup drive (1 TB)</span><span class="ar-on">Connect to File Explorer</span></div>
<table class="ar-list"><thead><tr><th>Name</th><th class="ar-hide">Type</th><th>Size</th></tr></thead><tbody>
{chr(10).join(f'<tr{f' class="{c}"' if c else ''}><td>{i}{n}</td><td class="ar-hide">{t}</td><td>{s}</td></tr>' for i,n,t,s,c in rows)}
</tbody></table>
<div class="ar-foot"><span>3 folders, 2 files</span><b>Copy 1 item...</b></div>
</div>
<figcaption>A simplified preview. The real app looks a little different.</figcaption>
</figure>'''
page=f'''<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>APFS Reader: open Mac drives on Windows, free</title>
<meta name="description" content="Plug a Mac (APFS) drive into a Windows PC, browse it, and copy your files off. Free, open source and read-only.">
<meta name="theme-color" content="#120A3A">
<link rel="canonical" href="https://corevisionai.space/apfs-reader/">
<meta property="og:title" content="APFS Reader: open Mac drives on Windows">
<meta property="og:description" content="Plug a Mac (APFS) drive into a Windows PC, browse it, and copy your files off. Free, open source and read-only.">
<meta property="og:url" content="https://corevisionai.space/apfs-reader/">
<meta property="og:type" content="website">
<link rel="icon" href="/home/apfs-reader.svg" type="image/svg+xml">
<link rel="stylesheet" href="/home/site.css?v=9c464dbe">
<link rel="stylesheet" href="/home/apfs-reader.css?v=1">
</head>
<body>
<div class="s0">
<header class="s1">
<div class="s2">
<a href="/" class="s3">CoreVision AI</a>
<nav aria-label="Main" class="s4">
<a href="/#projects" class="s5">Projects</a>
<a href="/about" class="s5">About</a>
<a href="#contact" class="s6">Contact</a>
</nav>
</div>
</header>
<main class="ar-body">
<section class="ar-hero" aria-labelledby="t">
<div class="ar-wrap ar-top">
<div class="ar-copy">
<div class="ar-name"><img src="/home/apfs-reader.svg" alt="" width="56" height="56">APFS Reader</div>
<h1 id="t">Open Mac drives on your Windows PC</h1>
<p class="ar-lead">Windows can't read drives formatted on a modern Mac. APFS Reader can. Plug one in, look through it and copy off what you need.</p>
<div class="ar-row">
<a class="ar-get" href="{URL}">Download for Windows</a>
<a class="ar-link" href="{SRC}">Source code</a>
</div>
<p class="ar-meta">Free beta, {SIZE}. For 64-bit Windows 10 and 11.</p>
</div>
{WIN}
</div>
</section>
<section aria-label="What it does">
<div class="ar-wrap ar-three">
<div><h3>Browse and copy</h3><p>Search by name, pick files or whole folders, and copy them to your PC. If a copy stops, run it again and it carries on.</p></div>
<div><h3>Use File Explorer</h3><p>One button gives the drive a letter, so your other programs can open its files too.</p></div>
<div><h3>Nothing gets changed</h3><p>It only reads the drive. It can't edit, delete or format anything on it, and your files never leave your computer.</p></div>
</div>
</section>
<section class="ar-tint" aria-labelledby="start">
<div class="ar-wrap">
<div class="ar-split">
<h2 id="start">Getting started</h2>
<ol class="ar-steps">
<li><strong>Run the installer.</strong> Windows will say the publisher is unknown, because this beta isn't signed. Choose More info, then Run anyway. You can check the file against the checksum below first.</li>
<li><strong>Open APFS Reader and plug in the drive.</strong> Windows asks for administrator permission, which reading a disk directly needs.</li>
<li><strong>Copy files, or connect the drive.</strong> Close the app before you unplug it.</li>
</ol>
</div>
<div class="ar-warn"><h3>If Windows offers to format the drive, choose Cancel</h3><p>Windows shows that message because it doesn't recognize Mac drives. Formatting would erase the drive.</p></div>
</div>
</section>
<section aria-labelledby="limits">
<div class="ar-wrap ar-split">
<h2 id="limits">What it can't do yet</h2>
<div>
<p>This is an early beta. So far it has been tested on one real Mac drive and a set of disk images, so keep a backup of anything you can't replace.</p>
<ul class="ar-no">
<li>Open password-protected (encrypted) drives</li>
<li>Read Fusion Drives, or the built-in drive of a newer Mac</li>
<li>Read older Mac OS Extended (HFS+) drives</li>
<li>Save, rename or delete files on the Mac drive</li>
</ul>
</div>
</div>
</section>
<section class="ar-tint" aria-labelledby="dl">
<div class="ar-wrap ar-split">
<div class="ar-copy"><h2 id="dl">Download</h2><a class="ar-get" href="{URL}">Download for Windows</a></div>
<div>
<dl class="ar-facts">
<div><dt>Version</dt><dd>{VER}</dd></div>
<div><dt>Size</dt><dd>{SIZE}</dd></div>
<div><dt>Needs</dt><dd>64-bit Windows 10 or 11</dd></div>
<div><dt>SHA-256</dt><dd><code>{SHA}</code></dd></div>
<div><dt>License</dt><dd>MIT. The <a href="{SRC}">source code</a> is on GitHub.</dd></div>
<div><dt>Also installs</dt><dd>WinFsp, the free driver that shows the drive in File Explorer. WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos, <a href="https://github.com/winfsp/winfsp">github.com/winfsp/winfsp</a></dd></div>
</dl>
</div>
</div>
</section>
<section id="contact" aria-labelledby="ct">
<div class="ar-wrap ar-split">
<h2 id="ct">Did it work on your drive?</h2>
<div>
<p>Either answer helps. If something went wrong, send me the message it showed and what kind of drive it is.</p>
<p><a href="mailto:corevisionai2026@gmail.com?subject=APFS%20Reader">corevisionai2026@gmail.com</a></p>
<p class="ar-small">APFS Reader is not made by or connected with Apple. Mac is a trademark of Apple Inc.</p>
</div>
</div>
</section>
</main>
<footer class="s99">
<div class="s100">
<span>© 2026 CoreVision AI</span>
<div class="s101">
<a href="/" class="s102">All projects</a>
<a href="{SRC}" class="s102">Source code</a>
</div>
</div>
</footer>
</div>
</body>
</html>
'''
open('index.html','w').write(page)
CARD='''<a class="s25 card" href="#apfs-reader">
<span class="s26">APFS Reader</span>
<span class="s27">Open Mac drives on a Windows PC.</span>
<span class="ar-tag">Free beta for Windows</span>
</a>
'''
SEC=f'''<section id="apfs-reader" class="ar-home" aria-labelledby="ar-title">
<div class="ar-wrap ar-top">
<div class="ar-copy rise">
<h2 id="ar-title">APFS Reader</h2>
<p class="ar-lead">Plug a Mac drive into a Windows PC and copy your files off. It's free, open source, and never changes what's on the drive.</p>
<div class="ar-row"><a class="ar-get" href="/apfs-reader/">Get APFS Reader</a></div>
<p class="ar-meta">Beta for 64-bit Windows 10 and 11</p>
</div>
{WIN}
</div>
</section>
'''
open('home-card.html','w').write(CARD); open('home-section.html','w').write(SEC)
