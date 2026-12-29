// The existing custom-domain Worker owns the browser demo and its source archives.
export default {
  fetch(request, env) {
    return env.DEMO.fetch(request);
  },
};
