import LegalPage from "@/components/LegalPage";
import { pageMetadata } from "@/lib/seo";

export const metadata = pageMetadata("/refunds");

export default function RefundsPage() {
  return <LegalPage path="/refunds" />;
}
