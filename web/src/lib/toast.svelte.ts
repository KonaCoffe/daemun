export const toast = $state({ message: "", show: false });
let timer: ReturnType<typeof setTimeout> | undefined;

export function say(message: string) {
  toast.message = message;
  toast.show = true;
  clearTimeout(timer);
  timer = setTimeout(() => (toast.show = false), 3200);
}
