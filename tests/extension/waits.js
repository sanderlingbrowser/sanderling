// A module that is not done at once. With `?fail`, it fails in the end.
await new Promise((resolve) => setTimeout(resolve, 5));
dispatchEvent(new Event("waited"));
if (import.meta.url.endsWith("?fail")) throw new Error("on purpose");
