// Author: Liz
import { AppShell } from "./app/AppShell";
import { ErrorBoundary } from "./components/ErrorBoundary";

export default function App() {
  return (
    <ErrorBoundary fallbackTitle="zTerm 界面渲染异常">
      <AppShell />
    </ErrorBoundary>
  );
}
