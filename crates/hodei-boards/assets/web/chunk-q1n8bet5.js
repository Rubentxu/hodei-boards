function h(){try{let f=globalThis.localStorage?.getItem("hodei.taskDensity");if(f==="compact"||f==="comfortable")return f;return"comfortable"}catch{return"comfortable"}}function j(f){try{globalThis.localStorage?.setItem("hodei.taskDensity",f)}catch{}}
export{h as Cf,j as Df};
