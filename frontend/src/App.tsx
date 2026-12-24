import {Navigate, Route, Routes} from 'react-router-dom';
import {AppShell} from './components/AppShell';
import {DiscordPage} from './pages/DiscordPage';
import {FactoryFloorPage} from './pages/FactoryFloorPage';

export function App() {
  return (
    <Routes>
      <Route element={<AppShell />}>
        <Route path="/" element={<FactoryFloorPage area="operations" />} />
        <Route path="/operations" element={<FactoryFloorPage area="operations" />} />
        <Route path="/automation" element={<FactoryFloorPage area="automation" />} />
        <Route path="/integrations" element={<FactoryFloorPage area="integrations" />} />
        <Route path="/discord" element={<DiscordPage />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
