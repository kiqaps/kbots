import { useQuery } from "@tanstack/react-query";
import { api } from "@/api/client";

export function useAuthStatus() {
  return useQuery({
    queryKey: ["auth", "status"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/auth/status");
      if (error || !data) {
        throw new Error("Failed to load auth status");
      }
      return data;
    },
  });
}
