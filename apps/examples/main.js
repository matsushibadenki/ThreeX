import * as THREE from '../../packages/threex/index.js';

const labels = {
  en: ['Rust + WASM + WebGPU cube demo', 'Rotate cube', 'Play', 'Pause', 'WebGPU initialization failed'],
  ja: ['Rust + WASM + WebGPUによる立方体デモ', '立方体を回転', '再生', '一時停止', 'WebGPUの初期化に失敗しました'],
  zh: ['Rust + WASM + WebGPU 立方体演示', '旋转立方体', '播放', '暂停', 'WebGPU 初始化失败'],
};
const language = document.querySelector('select');
const canvas = document.querySelector('canvas');
const rotate = document.getElementById('rotate');
const play = document.getElementById('play');
const description = document.getElementById('description');
const status = document.getElementById('status');
if (!language || !canvas || !(rotate instanceof HTMLButtonElement)
    || !(play instanceof HTMLButtonElement) || !description || !status) {
  throw new Error('Missing demo controls');
}

let playing = false;
const copy = () => labels[/** @type {keyof typeof labels} */ (language.value)];
const translate = () => {
  const text = copy();
  document.documentElement.lang = language.value === 'zh' ? 'zh-CN' : language.value;
  description.textContent = text[0];
  rotate.textContent = text[1];
  play.textContent = text[playing ? 3 : 2];
};
language.onchange = translate;
translate();

const scene = new THREE.Scene();
const camera = new THREE.PerspectiveCamera(60, 1, 0.1, 100);
camera.position.z = 4;
const cube = new THREE.Mesh(new THREE.BoxGeometry(), new THREE.MeshBasicMaterial({color: 0x44aa88}));
scene.add(cube);
const renderer = new THREE.WebGPURenderer({canvas});
const draw = () => renderer.render(scene, camera);

try {
  renderer.setParticleEmitter({count: 512, origin: [0, -0.65, 0], lifetime: 1.6, radius: 2.5});
  let elapsed = 0;
  await renderer.init();
  const resize = () => {
    const {width, height} = canvas.getBoundingClientRect();
    if (width < 1 || height < 1) return;
    renderer.setSize(width, height);
    camera.aspect = width / height;
    draw();
  };
  new ResizeObserver(resize).observe(canvas);
  rotate.onclick = () => {
    cube.rotation.y += 0.25;
    cube.rotation.x += 0.1;
    draw();
  };
  play.onclick = () => {
    playing = !playing;
    translate();
    /** @type {number | undefined} */
    let previous;
    renderer.setAnimationLoop(playing ? time => {
      const delta = Math.min(time - (previous ?? time), 100) / 1000;
      elapsed += delta;
      cube.rotation.y += delta;
      renderer.setParticleTime(elapsed);
      previous = time;
      draw();
    } : null);
  };
  resize();
  rotate.disabled = play.disabled = false;
} catch (error) {
  status.textContent = copy()[4] + '：' + (error instanceof Error ? error.message : String(error));
}
