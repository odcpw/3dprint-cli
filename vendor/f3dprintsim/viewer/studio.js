import * as THREE from 'three';
import {OrbitControls} from 'three/addons/controls/OrbitControls.js';

export function createStudio(canvas) {
  const renderer = new THREE.WebGLRenderer({canvas, antialias:true, powerPreference:'high-performance'});
  renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.35;
  renderer.outputColorSpace = THREE.SRGBColorSpace;
  renderer.localClippingEnabled = true;
  const scene = new THREE.Scene(); scene.background = new THREE.Color('#dce6df');
  const camera = new THREE.PerspectiveCamera(36, 1, .01, 10000); camera.up.set(0, 0, 1);
  scene.add(new THREE.HemisphereLight(0xffffff, 0x64847e, 2.1));
  for (const [colour, strength, xyz] of [[0xfffaed,3,[-100,-140,210]], [0xc6e7ef,1.2,[140,30,100]], [0xd4e4d2,.5,[0,-100,-100]]]) {
    const light = new THREE.DirectionalLight(colour, strength);light.position.set(...xyz);scene.add(light);
  }
  const controls = new OrbitControls(camera, canvas);
  controls.enableDamping = false; // Stable inspection; no idle motion or animation clock.
  controls.minDistance = .2; controls.maxDistance = 2000;
  controls.touches.ONE = THREE.TOUCH.ROTATE; controls.touches.TWO = THREE.TOUCH.DOLLY_PAN;
  const render = () => renderer.render(scene, camera);
  controls.addEventListener('change', render);
  const resize = new ResizeObserver(() => {
    const {width, height} = canvas.getBoundingClientRect();
    if (width < 2 || height < 2) return;
    renderer.setSize(Math.round(width), Math.round(height), false);
    camera.aspect = width / height; camera.updateProjectionMatrix();render();
  });
  resize.observe(canvas);
  function frame(box, mode='iso') {
    const center = box.getCenter(new THREE.Vector3()), size = box.getSize(new THREE.Vector3());
    const extent = Math.max(size.x, size.y, size.z, 1);
    const distance = extent * 1.5 / Math.min(camera.aspect, 1);
    const offset = mode === 'top' ? [0, -.0001, distance * 1.5] : mode === 'side' ? [0, -distance * 1.6, 0] : [distance * .7, -distance * 1.4, distance * .9];
    camera.position.copy(center).add(new THREE.Vector3(...offset));
    camera.near = Math.max(.001, extent / 10000);camera.far = Math.max(2000, extent * 150);
    camera.updateProjectionMatrix();controls.target.copy(center);controls.update();render();
  }
  function dispose() {
    resize.disconnect();controls.dispose();
    const geometries = new Set(), materials = new Set(), textures = new Set();
    scene.traverse(o => { if(o.geometry)geometries.add(o.geometry);for(const m of [].concat(o.material || []))materials.add(m); });
    for(const m of materials)for(const value of Object.values(m))if(value?.isTexture)textures.add(value);
    for(const t of textures)t.dispose();for(const m of materials)m.dispose();for(const g of geometries)g.dispose();
    scene.clear();renderer.dispose();renderer.forceContextLoss();
  }
  return {scene,camera,controls,renderer,render,frame,dispose};
}
